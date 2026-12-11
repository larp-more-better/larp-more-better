//! Mesh shader dynamic output allocation (`W5-MESH-ALLOC-V2`).
//!
//! Lowers guest `s_sendmsg(GS_ALLOC_REQ)` in two forms:
//! 1. [`plan`]: pure scalar prologue allocation expression without lane election.
//! 2. [`meeting`]: Wave64 flattened-lane-0 elected allocation (`v_cmpx_eq_u32 0, flat`),
//!    with Xbox DXC `(1, 1)` cull-sentinel unwrapping, early hoisting ahead of vertex
//!    fetches and per-vertex loops, post-election loop support, group-uniformity proof
//!    (`0 B` LDS and `0` barriers whenever counts are group-uniform), and `prims == 0`
//!    fast-exit return.

use super::*;

pub(super) enum Expr {
    Word(u32),
    Root(Value),
    Binary(Bin, Box<Self>, Box<Self>),
    Compare(u8, Box<Self>, Box<Self>),
    Choose(Box<Self>, Box<Self>, Box<Self>),
}

impl Expr {
    pub(super) fn has_runtime_input(&self) -> bool {
        match self {
            Self::Word(_) => false,
            Self::Root(_) => true,
            Self::Binary(_, a, b) | Self::Compare(_, a, b) => {
                a.has_runtime_input() || b.has_runtime_input()
            }
            Self::Choose(c, a, b) => {
                c.has_runtime_input() || a.has_runtime_input() || b.has_runtime_input()
            }
        }
    }
}

fn request(i: &Inst) -> bool {
    i.name() == "s_sendmsg" && matches!(i.fields, Fields::Sopp { imm } if imm == GS_ALLOC_REQ)
}

/// Whether the mesh program performs any side-effecting buffer, image, flat, or guest-LDS write
/// that would forbid returning early when `prims == 0`.
pub(super) fn has_side_effect_writes(x: &Parts<'_>) -> bool {
    let guest_lds = matches!(&x.native.io, StageIo::Ms(ms) if ms.lds_bytes > 0);
    for blk in &x.p.blocks {
        for i in &blk.insts {
            let name = i.name();
            match &i.fields {
                Fields::Buffer { .. }
                | Fields::Image { .. }
                | Fields::Flat { .. }
                | Fields::Smem { .. } => {
                    if name.contains("store") || name.contains("atomic") {
                        return true;
                    }
                }
                Fields::Ds { .. } if guest_lds => {
                    if !name.starts_with("ds_read")
                        && !name.starts_with("ds_swizzle")
                        && !name.contains("permute")
                    {
                        return true;
                    }
                }
                _ => {}
            }
        }
    }
    false
}

fn const_u32(op: Operand) -> Option<u32> {
    match op {
        Operand::Literal(k) => Some(k),
        Operand::Const(k @ 128..=192) => Some(u32::from(k - 128)),
        Operand::Const(k @ 193..=208) => Some(0u32.wrapping_sub(u32::from(k - 192))),
        _ => None,
    }
}

struct Slice<'a, 'p> {
    x: &'a Parts<'p>,
    defs: HashMap<Value, (&'p Inst, Reg)>,
    budget: usize,
}

impl Slice<'_, '_> {
    fn spend(&mut self) -> Option<()> {
        self.budget = self.budget.checked_sub(1)?;
        Some(())
    }

    fn operand(&mut self, i: &Inst, op: Operand) -> Option<Expr> {
        if let Some(k) = const_u32(op) {
            return Some(Expr::Word(k));
        }
        match op {
            Operand::Scalar { code, dwords: 1 } => self.value(i.read(Reg::S(code))?),
            _ => None,
        }
    }

    fn value(&mut self, v: Value) -> Option<Expr> {
        self.spend()?;
        if self
            .x
            .res
            .params
            .iter()
            .any(|&(w, p, _)| w == v && self.x.native.layout[p].root == RootType::Constants)
        {
            return Some(Expr::Root(v));
        }
        let &(i, reg) = self.defs.get(&v)?;
        let Fields::Sop { src, imm, .. } = &i.fields else {
            return None;
        };
        if i.name() == "s_movk_i32" && reg != Reg::Scc {
            let k = (*imm)? as i16;
            return Some(Expr::Word(i32::from(k) as u32));
        }
        let a = self.operand(i, *src.first()?)?;
        if i.name() == "s_mov_b32" && reg != Reg::Scc {
            return Some(a);
        }
        let b = self.operand(i, *src.get(1)?)?;
        if reg == Reg::Scc {
            let pred = match i.name() {
                "s_cmp_eq_u32" | "s_cmp_eq_i32" => pred::EQ,
                "s_cmp_lg_u32" | "s_cmp_lg_i32" => pred::NE,
                "s_cmp_lt_u32" => pred::IULT,
                "s_cmp_ge_u32" => pred::IUGE,
                "s_cmp_gt_u32" => pred::IUGT,
                "s_cmp_le_u32" => pred::IULE,
                _ => return None,
            };
            return Some(Expr::Compare(pred, Box::new(a), Box::new(b)));
        }
        let op = match i.name() {
            "s_or_b32" => Bin::Or,
            "s_and_b32" => Bin::And,
            "s_xor_b32" => Bin::Xor,
            "s_add_u32" | "s_add_i32" => Bin::Add,
            "s_sub_u32" | "s_sub_i32" => Bin::Sub,
            "s_lshl_b32" | "s_lshr_b32" => {
                let b = Expr::Binary(Bin::And, Box::new(b), Box::new(Expr::Word(31)));
                let op = if i.name() == "s_lshl_b32" {
                    Bin::Shl
                } else {
                    Bin::LShr
                };
                return Some(Expr::Binary(op, Box::new(a), Box::new(b)));
            }
            _ => return None,
        };
        Some(Expr::Binary(op, Box::new(a), Box::new(b)))
    }

    fn path(&mut self, b: usize) -> Option<Expr> {
        self.spend()?;
        let block = &self.x.p.blocks[b];
        for i in &block.insts {
            if request(i) {
                return self.value(i.read(Reg::S(crate::ir::M0))?);
            }
            if matches!(i.fields, Fields::Exp { .. }) {
                return None;
            }
        }
        match block.exit {
            Exit::End => Some(Expr::Word(0)),
            Exit::Jump(t) => (t > b).then(|| self.path(t))?,
            Exit::Branch { taken, not_taken } => {
                if taken <= b || not_taken <= b {
                    return None;
                }
                let branch = block.insts.last()?;
                let (yes, no) = match branch.name() {
                    "s_cbranch_scc1" => (taken, not_taken),
                    "s_cbranch_scc0" => (not_taken, taken),
                    _ => return None,
                };
                let cond = self.value(branch.read(Reg::Scc)?)?;
                Some(Expr::Choose(
                    Box::new(cond),
                    Box::new(self.path(yes)?),
                    Box::new(self.path(no)?),
                ))
            }
            Exit::Indirect => None,
        }
    }
}

/// Checks that `target` cannot be reached again starting from its own outgoing edges.
fn not_in_cycle(x: &Parts<'_>, target: usize) -> bool {
    let succs_of = |b: usize| -> Vec<usize> {
        let mut s = x.p.blocks[b].exit.successors().to_vec();
        match x.st.exits[b] {
            LaneExit::Jump(t) => s.push(t),
            LaneExit::Branch {
                taken, not_taken, ..
            } => s.extend([taken, not_taken]),
            _ => {}
        }
        s
    };
    let mut seen = HashSet::new();
    let mut todo = succs_of(target);
    while let Some(b) = todo.pop() {
        if b == target {
            return false;
        }
        if seen.insert(b) {
            todo.extend(succs_of(b));
        }
    }
    true
}

pub(super) fn plan(x: &Parts<'_>) -> Option<Expr> {
    let mut sites =
        x.p.blocks
            .iter()
            .enumerate()
            .flat_map(|(b, block)| block.insts.iter().filter(|i| request(i)).map(move |_| b));
    let site = sites.next()?;
    if sites.next().is_some() || !not_in_cycle(x, site) {
        return None;
    }
    let defs =
        x.p.blocks
            .iter()
            .flat_map(|b| &b.insts)
            .flat_map(|i| i.writes.iter().map(move |&(r, v)| (v, (i, r))))
            .collect();
    Slice {
        x,
        defs,
        budget: 96,
    }
    .path(0)
}

impl Lower<'_> {
    fn mesh_expr(&mut self, expr: &Expr) -> V {
        let e = self.s.entry;
        match expr {
            Expr::Word(k) => self.s.m.i32(*k),
            Expr::Root(v) => self.i32_of(*v).expect("a root constant"),
            Expr::Binary(op, a, b) => {
                let a = self.mesh_expr(a);
                let b = self.mesh_expr(b);
                self.s.m.bin(e, *op, a, b)
            }
            Expr::Compare(p, a, b) => {
                let a = self.mesh_expr(a);
                let b = self.mesh_expr(b);
                self.s.m.cmp(e, *p, a, b)
            }
            Expr::Choose(c, a, b) => {
                let c = self.mesh_expr(c);
                let a = self.mesh_expr(a);
                let b = self.mesh_expr(b);
                self.s.m.select(e, c, a, b)
            }
        }
    }

    pub(super) fn allocate_mesh(&mut self, plan: &Expr, m: super::super::shader::Mesh) -> (V, V) {
        let packed = self.mesh_expr(plan);
        self.unpack_mesh(packed, m)
    }

    fn unpack_mesh(&mut self, packed: V, m: super::super::shader::Mesh) -> (V, V) {
        let e = self.cur;
        // RDNA 2 ISA 12.5.1: [9:0] vertices, [22:12] primitives.
        let mut count = |shift, mask, limit| {
            let shift = self.s.m.i32(shift);
            let mask = self.s.m.i32(mask);
            let limit = self.s.m.i32(limit);
            let x = self.s.m.bin(e, Bin::LShr, packed, shift);
            let x = self.s.m.bin(e, Bin::And, x, mask);
            let inside = self.s.m.cmp(e, pred::IULT, x, limit);
            self.s.m.select(e, inside, x, limit)
        };
        let v = count(0, 0x3ff, m.max_vertices);
        let p = count(12, 0x7ff, m.max_primitives);
        let z = self.s.m.i32(0);
        let empty_v = self.s.m.cmp(e, pred::EQ, v, z);
        let p = self.s.m.select(e, empty_v, z, p);
        let empty_p = self.s.m.cmp(e, pred::EQ, p, z);
        let v = self.s.m.select(e, empty_p, z, v);
        (v, p)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum At {
    BeforeInst(usize, usize),
    BlockEnd(usize),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct CountVal {
    pub base: Value,
    pub add: u32,
}

#[derive(Clone, Copy)]
pub(super) struct Meeting {
    pub at: At,
    pub vertices: CountVal,
    pub primitives: CountVal,
    pub incoming_exec: Bool,
    pub cull_out_of_range: bool,
    pub group_uniform: bool,
}

fn scalar(i: &Inst, word: Operand) -> Option<Value> {
    if let Operand::Scalar { code, dwords: 1 } = word {
        i.read(Reg::S(code))
    } else {
        None
    }
}

fn scalar_pair(i: &Inst, word: Operand) -> Option<(Value, Value)> {
    if let Operand::Scalar { code, dwords: 2 } = word {
        Some((i.read(Reg::S(code))?, i.read(Reg::S(code + 1))?))
    } else {
        None
    }
}

fn vector(i: &Inst, word: Operand) -> Option<Value> {
    if let Operand::Vector { reg, dwords: 1 } = word {
        i.read(Reg::V(reg))
    } else {
        None
    }
}

fn sources<'a>(i: &'a Inst, name: &str) -> Option<&'a [Operand]> {
    if i.name() != name {
        return None;
    }
    match &i.fields {
        Fields::Sop { src, .. } => Some(src),
        Fields::Valu(v)
            if v.neg == 0
                && v.abs == 0
                && v.neg_hi == 0
                && v.opsel == 0
                && v.opsel_hi == 0
                && !v.clamp
                && v.omod == 0
                && v.sdwa.is_none()
                && v.dpp.is_none() =>
        {
            Some(&v.src)
        }
        _ => None,
    }
}

fn is_flat(x: &Parts<'_>, flat: Value) -> Option<()> {
    let entry = &x.p.blocks[0];
    let def = |v: Value| {
        entry.insts.iter().enumerate().find_map(|(n, i)| {
            (i.writes.iter().any(|&(_, w)| w == v) && x.st.guards[0][n].is_none()).then_some(i)
        })
    };
    let add = def(flat)?;
    let &[wave, Operand::Const(134), lane] = sources(add, "v_lshl_add_u32")? else {
        return None;
    };
    let hi = def(vector(add, lane)?)?;
    let &[Operand::Const(193), lo] = sources(hi, "v_mbcnt_hi_u32_b32")? else {
        return None;
    };
    let lo = def(vector(hi, lo)?)?;
    if sources(lo, "v_mbcnt_lo_u32_b32")? != [Operand::Const(193), Operand::Const(128)] {
        return None;
    }
    let wave = def(scalar(add, wave)?)?;
    let &[info, Operand::Literal(0x40018)] = sources(wave, "s_bfe_u32")? else {
        return None;
    };
    let info = scalar(wave, info)?;
    x.io.inputs
        .contains(&(info, Input::MergedWaveInfo))
        .then_some(())
}

/// Every path from entry `0` in both native and structured CFGs reaches `target`
/// acyclically (`s > b`) before any export or exit, and `target` cannot be re-entered.
fn acyclic_postdom_from_entry(x: &Parts<'_>, target: usize, allow_target_insts: bool) -> bool {
    if !not_in_cycle(x, target) {
        return false;
    }
    let mut seen = HashSet::new();
    let mut todo = vec![0usize];
    while let Some(b) = todo.pop() {
        if b == target {
            if allow_target_insts
                && x.p.blocks[b]
                    .insts
                    .iter()
                    .any(|i| matches!(i.fields, Fields::Exp { .. }))
            {
                return false;
            }
            continue;
        }
        if !seen.insert(b) {
            continue;
        }
        if x.p.blocks[b]
            .insts
            .iter()
            .any(|i| matches!(i.fields, Fields::Exp { .. }))
        {
            return false;
        }
        let mut go = |s: usize| {
            if s <= b || s > target {
                false
            } else {
                todo.push(s);
                true
            }
        };
        match x.st.exits[b] {
            LaneExit::Jump(s) if go(s) => {}
            LaneExit::Branch {
                taken, not_taken, ..
            } if go(taken) && go(not_taken) => {}
            _ => return false,
        }
        let native = x.p.blocks[b].exit.successors();
        if native.is_empty() || !native.into_iter().all(go) {
            return false;
        }
    }
    true
}

/// General post-dominance check allowing structured loops before `meet`:
/// every path from `0` must pass through `meet` before any `Exp` or `End`,
/// `meet` itself is reached by all lanes (`reach[meet] == Bool::TRUE`),
/// and `meet` cannot reach itself again (post-election loops are allowed).
fn postdom_before_exports(x: &Parts<'_>, meet: usize) -> bool {
    if x.st.reach[meet] != Bool::TRUE || !not_in_cycle(x, meet) {
        return false;
    }
    let mut seen = HashSet::new();
    let mut todo = vec![0usize];
    while let Some(b) = todo.pop() {
        if b == meet || !seen.insert(b) {
            continue;
        }
        if x.p.blocks[b]
            .insts
            .iter()
            .any(|i| matches!(i.fields, Fields::Exp { .. }))
        {
            return false;
        }
        let mut step_ok = true;
        match x.st.exits[b] {
            LaneExit::Jump(s) => todo.push(s),
            LaneExit::Branch {
                taken, not_taken, ..
            } => todo.extend([taken, not_taken]),
            _ => step_ok = false,
        }
        let native = x.p.blocks[b].exit.successors();
        if !step_ok || native.is_empty() {
            return false;
        }
        todo.extend(native);
    }
    true
}

type InstDef<'p> = (usize, usize, &'p Inst, Reg);

/// Recognises Xbox DXC's RDNA2 `(1, 1)` out-of-range / zero-count mesh allocation sentinel:
/// `bad = (raw_v == 0) | (raw_p == 0) | (max_v < raw_v) | (max_p < raw_p)`,
/// `elected_v = readfirstlane(bad ? 1 : raw_v)`, `elected_p = readfirstlane(bad ? 1 : raw_p)`,
/// with the `bad` fallthrough block exporting only a null position and `0x8000_0000` culled triangle.
fn unwrap_cull_sentinel(
    x: &Parts<'_>,
    defs: &HashMap<Value, InstDef<'_>>,
    pred: usize,
    send_b: usize,
    mask_inst: &Inst,
    elected_v: Value,
    elected_p: Value,
    ms: &crate::native::MeshIo,
) -> Option<(Value, Value)> {
    let &(b_rv, _, rfl_v, _) = defs.get(&elected_v)?;
    let &(b_rp, _, rfl_p, _) = defs.get(&elected_p)?;
    if b_rv != pred || b_rp != pred {
        return None;
    }
    let &[sel_v_op] = sources(rfl_v, "v_readfirstlane_b32")? else {
        return None;
    };
    let &[sel_p_op] = sources(rfl_p, "v_readfirstlane_b32")? else {
        return None;
    };
    let &(b_cv, _, cnd_v, _) = defs.get(&vector(rfl_v, sel_v_op)?)?;
    let &(b_cp, _, cnd_p, _) = defs.get(&vector(rfl_p, sel_p_op)?)?;
    if b_cv != pred || b_cp != pred {
        return None;
    }
    let &[raw_v_op, Operand::Const(129), bad_v_op] = sources(cnd_v, "v_cndmask_b32")? else {
        return None;
    };
    let &[raw_p_op, Operand::Const(129), bad_p_op] = sources(cnd_p, "v_cndmask_b32")? else {
        return None;
    };
    let raw_v = scalar(cnd_v, raw_v_op)?;
    let raw_p = scalar(cnd_p, raw_p_op)?;
    let bad_pair = scalar_pair(cnd_v, bad_v_op)?;
    if scalar_pair(cnd_p, bad_p_op)? != bad_pair {
        return None;
    }
    // `send_b` computes `vcc = exec & ~bad` and skips `cull_b` when `!bad`.
    let &[_, mask_bad_op] = sources(mask_inst, "s_andn2_b64")? else {
        return None;
    };
    if scalar_pair(mask_inst, mask_bad_op)? != bad_pair {
        return None;
    }
    let send_blk = &x.p.blocks[send_b];
    let Exit::Branch {
        taken: join_b,
        not_taken: cull_b,
    } = send_blk.exit
    else {
        return None;
    };
    if send_blk.insts.last()?.name() != "s_cbranch_vccnz" {
        return None;
    }
    let cull_blk = &x.p.blocks[cull_b];
    if cull_blk.exit != Exit::Jump(join_b) {
        return None;
    }
    let mut bfrev_val = None;
    let mut null_pos = false;
    let mut culled_prim = false;
    for inst in &cull_blk.insts {
        if inst.name() == "s_barrier" {
            continue;
        }
        if let Some(&[Operand::Const(129)]) = sources(inst, "v_bfrev_b32") {
            bfrev_val = inst.writes.first().map(|w| w.1);
            continue;
        }
        match &inst.fields {
            Fields::Exp {
                target: 12,
                src: [None, None, None, None],
                ..
            } => {
                null_pos = true;
            }
            Fields::Exp {
                target: 20,
                src: [Some(op), None, None, None],
                ..
            } if vector(inst, *op) == bfrev_val && bfrev_val.is_some() => {
                culled_prim = true;
            }
            _ => return None,
        }
    }
    if !null_pos || !culled_prim {
        return None;
    }
    // Verify `bad_pair` is the exact dataflow OR of the 4 compares:
    // `raw_v == 0`, `raw_p == 0`, `max_v < raw_v`, `max_p < raw_p`.
    let scalar_const = |i: &Inst, op: Operand| -> Option<u32> {
        if let Some(k) = const_u32(op) {
            return Some(k);
        }
        let v = scalar(i, op)?;
        let &(_, _, def_i, _) = defs.get(&v)?;
        if def_i.name() == "s_movk_i32"
            && let Fields::Sop { imm: Some(imm), .. } = def_i.fields
        {
            return Some(i32::from(imm as i16) as u32);
        }
        if let Some(&[src0]) = sources(def_i, "s_mov_b32") {
            return const_u32(src0);
        }
        None
    };
    let is_exec_or_ones = |op: Operand| -> bool {
        matches!(
            op,
            Operand::Scalar {
                code: crate::ir::EXEC,
                dwords: 2
            } | Operand::Const(193)
        )
    };
    let classify_cmp = |inst: &Inst| -> Option<u8> {
        if let Some(&[a, b]) = sources(inst, "s_cmp_eq_u32") {
            if (scalar(inst, a) == Some(raw_v) && scalar_const(inst, b) == Some(0))
                || (scalar_const(inst, a) == Some(0) && scalar(inst, b) == Some(raw_v))
            {
                return Some(1 << 0);
            }
            if (scalar(inst, a) == Some(raw_p) && scalar_const(inst, b) == Some(0))
                || (scalar_const(inst, a) == Some(0) && scalar(inst, b) == Some(raw_p))
            {
                return Some(1 << 1);
            }
        } else if let Some(&[a, b]) = sources(inst, "s_cmp_lt_u32") {
            if scalar_const(inst, a) == Some(ms.max_vertices) && scalar(inst, b) == Some(raw_v) {
                return Some(1 << 2);
            }
            if scalar_const(inst, a) == Some(ms.max_primitives) && scalar(inst, b) == Some(raw_p) {
                return Some(1 << 3);
            }
        } else if let Some(&[a, b]) = sources(inst, "s_cmp_gt_u32") {
            if scalar(inst, a) == Some(raw_v) && scalar_const(inst, b) == Some(ms.max_vertices) {
                return Some(1 << 2);
            }
            if scalar(inst, a) == Some(raw_p) && scalar_const(inst, b) == Some(ms.max_primitives) {
                return Some(1 << 3);
            }
        }
        None
    };

    fn trace_bad_mask(
        defs: &HashMap<Value, InstDef<'_>>,
        val: Value,
        budget: &mut usize,
        is_exec_or_ones: &dyn Fn(Operand) -> bool,
        classify_cmp: &dyn Fn(&Inst) -> Option<u8>,
    ) -> Option<u8> {
        *budget = budget.checked_sub(1)?;
        let &(_, _, inst, reg) = defs.get(&val)?;
        let name = inst.name();
        if reg == Reg::Scc {
            if let Some(bit) = classify_cmp(inst) {
                return Some(bit);
            }
            if let Some(&[a, b]) = sources(inst, "s_cmp_eq_u32") {
                if const_u32(b) == Some(1)
                    && let Some(sv) = scalar(inst, a)
                {
                    return trace_bad_mask(defs, sv, budget, is_exec_or_ones, classify_cmp);
                }
                if const_u32(a) == Some(1)
                    && let Some(sv) = scalar(inst, b)
                {
                    return trace_bad_mask(defs, sv, budget, is_exec_or_ones, classify_cmp);
                }
            }
            if let Some(&[a, b]) = sources(inst, "s_cmp_lg_u32") {
                if const_u32(b) == Some(0)
                    && let Some(sv) = scalar(inst, a)
                {
                    return trace_bad_mask(defs, sv, budget, is_exec_or_ones, classify_cmp);
                }
                if const_u32(a) == Some(0)
                    && let Some(sv) = scalar(inst, b)
                {
                    return trace_bad_mask(defs, sv, budget, is_exec_or_ones, classify_cmp);
                }
            }
            return None;
        }
        match name {
            "s_cselect_b64" | "s_cselect_b32" => {
                let Fields::Sop { src, .. } = &inst.fields else {
                    return None;
                };
                let &[t_op, f_op] = src.as_slice() else {
                    return None;
                };
                let t_ok = is_exec_or_ones(t_op)
                    || const_u32(t_op) == Some(1)
                    || scalar_pair(inst, t_op)
                        .and_then(|(lo, _)| defs.get(&lo))
                        .is_some_and(|&(_, _, di, _)| {
                            sources(di, "s_mov_b64")
                                .is_some_and(|s| s.len() == 1 && is_exec_or_ones(s[0]))
                        });
                if !t_ok || const_u32(f_op) != Some(0) {
                    return None;
                }
                let scc = inst.read(Reg::Scc)?;
                trace_bad_mask(defs, scc, budget, is_exec_or_ones, classify_cmp)
            }
            "s_or_b64" => {
                let &[a, b] = sources(inst, "s_or_b64")? else {
                    return None;
                };
                let (alo, _) = scalar_pair(inst, a)?;
                let (blo, _) = scalar_pair(inst, b)?;
                Some(
                    trace_bad_mask(defs, alo, budget, is_exec_or_ones, classify_cmp)?
                        | trace_bad_mask(defs, blo, budget, is_exec_or_ones, classify_cmp)?,
                )
            }
            "s_or_b32" => {
                let &[a, b] = sources(inst, "s_or_b32")? else {
                    return None;
                };
                Some(
                    trace_bad_mask(
                        defs,
                        scalar(inst, a)?,
                        budget,
                        is_exec_or_ones,
                        classify_cmp,
                    )? | trace_bad_mask(
                        defs,
                        scalar(inst, b)?,
                        budget,
                        is_exec_or_ones,
                        classify_cmp,
                    )?,
                )
            }
            "s_mov_b64" => {
                let &[a] = sources(inst, "s_mov_b64")? else {
                    return None;
                };
                let (alo, _) = scalar_pair(inst, a)?;
                trace_bad_mask(defs, alo, budget, is_exec_or_ones, classify_cmp)
            }
            "s_mov_b32" => {
                let &[a] = sources(inst, "s_mov_b32")? else {
                    return None;
                };
                trace_bad_mask(
                    defs,
                    scalar(inst, a)?,
                    budget,
                    is_exec_or_ones,
                    classify_cmp,
                )
            }
            "s_and_b64" => {
                let &[a, b] = sources(inst, "s_and_b64")? else {
                    return None;
                };
                if is_exec_or_ones(a) {
                    let (blo, _) = scalar_pair(inst, b)?;
                    trace_bad_mask(defs, blo, budget, is_exec_or_ones, classify_cmp)
                } else if is_exec_or_ones(b) {
                    let (alo, _) = scalar_pair(inst, a)?;
                    trace_bad_mask(defs, alo, budget, is_exec_or_ones, classify_cmp)
                } else {
                    None
                }
            }
            "s_and_b32" => {
                let &[a, b] = sources(inst, "s_and_b32")? else {
                    return None;
                };
                if const_u32(a) == Some(1) {
                    trace_bad_mask(
                        defs,
                        scalar(inst, b)?,
                        budget,
                        is_exec_or_ones,
                        classify_cmp,
                    )
                } else if const_u32(b) == Some(1) {
                    trace_bad_mask(
                        defs,
                        scalar(inst, a)?,
                        budget,
                        is_exec_or_ones,
                        classify_cmp,
                    )
                } else {
                    None
                }
            }
            "v_readfirstlane_b32" => {
                let &[v_op] = sources(inst, "v_readfirstlane_b32")? else {
                    return None;
                };
                trace_bad_mask(
                    defs,
                    vector(inst, v_op)?,
                    budget,
                    is_exec_or_ones,
                    classify_cmp,
                )
            }
            "v_cndmask_b32" => {
                let &[f_op, t_op, m_op] = sources(inst, "v_cndmask_b32")? else {
                    return None;
                };
                if const_u32(f_op) != Some(0) || const_u32(t_op) != Some(1) {
                    return None;
                }
                let (mlo, _) = scalar_pair(inst, m_op)?;
                trace_bad_mask(defs, mlo, budget, is_exec_or_ones, classify_cmp)
            }
            _ => None,
        }
    }

    let mut budget = 64usize;
    let mask_bits = trace_bad_mask(
        defs,
        bad_pair.0,
        &mut budget,
        &is_exec_or_ones,
        &classify_cmp,
    )?;
    (mask_bits == 0b1111).then_some((raw_v, raw_p))
}

fn peel_const_add(defs: &HashMap<Value, InstDef<'_>>, v: Value) -> CountVal {
    if let Some(&(_, _, inst, reg)) = defs.get(&v)
        && reg != Reg::Scc
        && matches!(inst.name(), "s_add_i32" | "s_add_u32")
        && let Fields::Sop { src, .. } = &inst.fields
        && src.len() == 2
    {
        if let (Some(base), Some(k)) = (scalar(inst, src[0]), const_u32(src[1])) {
            return CountVal { base, add: k };
        }
        if let (Some(k), Some(base)) = (const_u32(src[0]), scalar(inst, src[1])) {
            return CountVal { base, add: k };
        }
    }
    CountVal { base: v, add: 0 }
}

fn operand_well_formed(op: Operand) -> bool {
    match op {
        Operand::Scalar { code, .. } => code <= 254,
        Operand::Vector { .. } | Operand::Literal(_) => true,
        Operand::Const(k) => matches!(k, 128..=208 | 240..=248 | 251..=254),
        Operand::Attr { .. } => false,
    }
}

fn sop_opcode_whitelisted(name: &str) -> bool {
    name.starts_with("s_cmp_")
        || name.starts_with("s_cmpk_")
        || name.starts_with("s_bitcmp")
        || matches!(
            name,
            "s_mov_b32"
                | "s_mov_b64"
                | "s_movk_i32"
                | "s_cmovk_i32"
                | "s_cmov_b32"
                | "s_cmov_b64"
                | "s_cselect_b32"
                | "s_cselect_b64"
                | "s_add_u32"
                | "s_add_i32"
                | "s_sub_u32"
                | "s_sub_i32"
                | "s_addc_u32"
                | "s_subb_u32"
                | "s_addk_i32"
                | "s_mul_i32"
                | "s_mul_hi_u32"
                | "s_mul_hi_i32"
                | "s_mulk_i32"
                | "s_min_i32"
                | "s_min_u32"
                | "s_max_i32"
                | "s_max_u32"
                | "s_abs_i32"
                | "s_absdiff_i32"
                | "s_sext_i32_i8"
                | "s_sext_i32_i16"
                | "s_and_b32"
                | "s_and_b64"
                | "s_or_b32"
                | "s_or_b64"
                | "s_xor_b32"
                | "s_xor_b64"
                | "s_andn2_b32"
                | "s_andn2_b64"
                | "s_orn2_b32"
                | "s_orn2_b64"
                | "s_nand_b32"
                | "s_nand_b64"
                | "s_nor_b32"
                | "s_nor_b64"
                | "s_xnor_b32"
                | "s_xnor_b64"
                | "s_not_b32"
                | "s_not_b64"
                | "s_lshl_b32"
                | "s_lshl_b64"
                | "s_lshr_b32"
                | "s_lshr_b64"
                | "s_ashr_i32"
                | "s_ashr_i64"
                | "s_lshl1_add_u32"
                | "s_lshl2_add_u32"
                | "s_lshl3_add_u32"
                | "s_lshl4_add_u32"
                | "s_bfe_u32"
                | "s_bfe_i32"
                | "s_bfe_u64"
                | "s_bfe_i64"
                | "s_bfm_b32"
                | "s_bfm_b64"
                | "s_brev_b32"
                | "s_brev_b64"
                | "s_bitset0_b32"
                | "s_bitset1_b32"
                | "s_bitset0_b64"
                | "s_bitset1_b64"
                | "s_pack_ll_b32_b16"
                | "s_pack_lh_b32_b16"
                | "s_pack_hh_b32_b16"
                | "s_bcnt0_i32_b32"
                | "s_bcnt0_i32_b64"
                | "s_bcnt1_i32_b32"
                | "s_bcnt1_i32_b64"
                | "s_ff0_i32_b32"
                | "s_ff0_i32_b64"
                | "s_ff1_i32_b32"
                | "s_ff1_i32_b64"
                | "s_flbit_i32_b32"
                | "s_flbit_i32_b64"
                | "s_flbit_i32"
                | "s_flbit_i32_i64"
        )
}

/// Pure per-lane deterministic VALU opcodes that unconditionally overwrite all 32 bits of each
/// written destination VGPR when `EXEC == -1` and no structured guard is active.
fn valu_full_overwrite_whitelisted(name: &str) -> bool {
    (name.starts_with("v_cmp_") && !name.starts_with("v_cmpx_"))
        || matches!(
            name,
            "v_readfirstlane_b32"
                | "v_mov_b32"
                | "v_movrels_b32"
                | "v_cndmask_b32"
                | "v_add_nc_u32"
                | "v_sub_nc_u32"
                | "v_subrev_nc_u32"
                | "v_add_nc_i32"
                | "v_sub_nc_i32"
                | "v_add_co_u32"
                | "v_sub_co_u32"
                | "v_subrev_co_u32"
                | "v_add_co_ci_u32"
                | "v_sub_co_ci_u32"
                | "v_subrev_co_ci_u32"
                | "v_add3_u32"
                | "v_lshl_add_u32"
                | "v_add_lshl_u32"
                | "v_lshl_or_b32"
                | "v_and_or_b32"
                | "v_or3_b32"
                | "v_xor3_b32"
                | "v_xnor_b32"
                | "v_mul_lo_u32"
                | "v_mul_hi_u32"
                | "v_mul_hi_i32"
                | "v_mul_i32_i24"
                | "v_mul_hi_i32_i24"
                | "v_mul_u32_u24"
                | "v_mul_hi_u32_u24"
                | "v_mad_u32_u24"
                | "v_mad_i32_i24"
                | "v_mad_u64_u32"
                | "v_mad_i64_i32"
                | "v_min_i32"
                | "v_min_u32"
                | "v_max_i32"
                | "v_max_u32"
                | "v_min3_i32"
                | "v_min3_u32"
                | "v_max3_i32"
                | "v_max3_u32"
                | "v_med3_i32"
                | "v_med3_u32"
                | "v_and_b32"
                | "v_or_b32"
                | "v_xor_b32"
                | "v_not_b32"
                | "v_bfrev_b32"
                | "v_bcnt_u32_b32"
                | "v_ffbh_u32"
                | "v_ffbh_i32"
                | "v_ffbl_b32"
                | "v_bfe_u32"
                | "v_bfe_i32"
                | "v_bfi_b32"
                | "v_bfm_b32"
                | "v_alignbit_b32"
                | "v_alignbyte_b32"
                | "v_perm_b32"
                | "v_lshlrev_b32"
                | "v_lshrrev_b32"
                | "v_ashrrev_i32"
                | "v_lshlrev_b64"
                | "v_lshrrev_b64"
                | "v_ashrrev_i64"
                | "v_add_f32"
                | "v_sub_f32"
                | "v_subrev_f32"
                | "v_mul_f32"
                | "v_mul_legacy_f32"
                | "v_min_f32"
                | "v_max_f32"
                | "v_min3_f32"
                | "v_max3_f32"
                | "v_med3_f32"
                | "v_fma_f32"
                | "v_fmaak_f32"
                | "v_fmamk_f32"
                | "v_mad_f32"
                | "v_madak_f32"
                | "v_madmk_f32"
                | "v_mad_legacy_f32"
                | "v_fma_mix_f32"
                | "v_rcp_f32"
                | "v_rcp_iflag_f32"
                | "v_rsq_f32"
                | "v_sqrt_f32"
                | "v_sin_f32"
                | "v_cos_f32"
                | "v_log_f32"
                | "v_exp_f32"
                | "v_fract_f32"
                | "v_trunc_f32"
                | "v_ceil_f32"
                | "v_rndne_f32"
                | "v_floor_f32"
                | "v_cvt_f32_i32"
                | "v_cvt_f32_u32"
                | "v_cvt_i32_f32"
                | "v_cvt_u32_f32"
                | "v_cvt_f32_f16"
                | "v_cvt_pkrtz_f16_f32"
                | "v_pack_b32_f16"
                | "v_cvt_f32_ubyte0"
                | "v_cvt_f32_ubyte1"
                | "v_cvt_f32_ubyte2"
                | "v_cvt_f32_ubyte3"
        )
}

/// VALU opcodes that also genuinely read their old destination VGPR (`acc` / swap).
fn valu_rmw_whitelisted(name: &str) -> bool {
    matches!(
        name,
        "v_fmac_f32" | "v_mac_f32" | "v_mac_legacy_f32" | "v_swap_b32"
    )
}

struct UniformProver<'a, 'p> {
    x: &'a Parts<'p>,
    defs: &'a HashMap<Value, InstDef<'p>>,
    phis: HashMap<Value, (usize, &'p crate::ir::Phi)>,
    full_exec_lo: Option<Value>,
    has_memory_writes: bool,
    memo: HashMap<Value, bool>,
    visiting: HashSet<Value>,
}

impl<'a, 'p> UniformProver<'a, 'p> {
    fn new(x: &'a Parts<'p>, defs: &'a HashMap<Value, InstDef<'p>>) -> Self {
        let phis =
            x.p.blocks
                .iter()
                .enumerate()
                .flat_map(|(b, blk)| blk.phis.iter().map(move |phi| (phi.value, (b, phi))))
                .collect();
        let full_exec_lo = x.p.blocks[0].insts.iter().find_map(|i| {
            (i.name() == "s_mov_b64"
                && matches!(&i.fields, Fields::Sop { dst: Some(Operand::Scalar { code: crate::ir::EXEC, dwords: 2 }), src, .. } if src.as_slice() == [Operand::Const(193)]))
            .then(|| i.write(Reg::S(crate::ir::EXEC)))
            .flatten()
        });
        let has_memory_writes = has_side_effect_writes(x);
        Self {
            x,
            defs,
            phis,
            full_exec_lo,
            has_memory_writes,
            memo: HashMap::new(),
            visiting: HashSet::new(),
        }
    }

    fn exec_is_full(&self, i: &Inst) -> bool {
        let Some(lo) = i.read(Reg::S(EXEC)) else {
            return true;
        };
        if Some(lo) == self.full_exec_lo {
            return true;
        }
        if let Some(&(_, _, def_i, _)) = self.defs.get(&lo)
            && def_i.name() == "s_mov_b64"
            && let Fields::Sop { src, .. } = &def_i.fields
        {
            if src.as_slice() == [Operand::Const(193)] {
                return true;
            }
            if let [Operand::Scalar { code, dwords: 2 }] = src.as_slice()
                && let Some(prev) = def_i.read(Reg::S(*code))
            {
                return Some(prev) == self.full_exec_lo;
            }
        }
        false
    }

    fn bool_is_uniform(&mut self, cond: Bool) -> bool {
        self.x
            .st
            .bools
            .support(cond)
            .into_iter()
            .all(|a| matches!(a, Atom::Uniform(uv) if self.val_uniform(uv)))
    }

    /// Checks EVERY `(Reg, Value)` pair in `inst.reads` (including implicit old-dst on SOPK/SOP1/SOP2,
    /// `SCC`, `VCC`, `M0`, and `EXEC` via `exec_is_full`).
    fn all_inst_reads_uniform(&mut self, inst: &Inst) -> bool {
        inst.reads.iter().all(|&(reg, rv)| match reg {
            Reg::S(c) if c == crate::ir::EXEC || c == crate::ir::EXEC + 1 => {
                self.exec_is_full(inst)
            }
            _ => self.val_uniform(rv),
        })
    }

    /// For an explicitly whitelisted full-dword-overwrite vector instruction with full `EXEC` and
    /// no guard, checks every `(Reg, Value)` in `inst.reads` except the disabled-EXEC VGPR
    /// preservation read appended by `ir::build` for write-only destination VGPRs.
    fn all_operand_reads_uniform(&mut self, inst: &Inst) -> bool {
        let op_reads = crate::ir::operand_reads(self.x.p, inst);
        inst.reads.iter().all(|&(reg, rv)| {
            if matches!(reg, Reg::V(_)) && !op_reads.contains(&reg) {
                return true;
            }
            match reg {
                Reg::S(c) if c == crate::ir::EXEC || c == crate::ir::EXEC + 1 => {
                    self.exec_is_full(inst)
                }
                _ => self.val_uniform(rv),
            }
        })
    }

    fn block_branch_uniform(&mut self, b: usize) -> bool {
        let blk = &self.x.p.blocks[b];
        match blk.exit {
            Exit::Jump(s) => {
                s > b
                    && blk
                        .insts
                        .last()
                        .is_none_or(|i| i.name() != "s_cbranch_execz" || self.exec_is_full(i))
            }
            Exit::Branch { taken, not_taken } => {
                if taken <= b || not_taken <= b {
                    return false;
                }
                let Some(br) = blk.insts.last() else {
                    return false;
                };
                match br.name() {
                    "s_cbranch_scc0" | "s_cbranch_scc1" => self.all_inst_reads_uniform(br),
                    "s_cbranch_vccz" | "s_cbranch_vccnz" => {
                        let Some(vcc_lo) = br.read(Reg::S(crate::ir::VCC)) else {
                            return false;
                        };
                        let Some(&(_, _, vcc_i, _)) = self.defs.get(&vcc_lo) else {
                            return false;
                        };
                        matches!(vcc_i.name(), "s_and_b64" | "s_or_b64")
                            && self.exec_is_full(vcc_i)
                            && self.all_inst_reads_uniform(vcc_i)
                            && vcc_i.reads.iter().all(|&(_, rv)| {
                                self.x
                                    .st
                                    .masks
                                    .get(&rv)
                                    .is_none_or(|&mb| self.bool_is_uniform(mb))
                            })
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn reach_is_uniform(&mut self, b: usize) -> bool {
        let reach = self.x.st.reach[b];
        if reach == Bool::FALSE {
            return false;
        }
        self.bool_is_uniform(reach)
    }

    fn val_uniform(&mut self, v: Value) -> bool {
        if let Some(&ans) = self.memo.get(&v) {
            return ans;
        }
        if !self.visiting.insert(v) {
            return false;
        }
        let ans = self.compute_uniform(v);
        self.visiting.remove(&v);
        self.memo.insert(v, ans);
        ans
    }

    fn compute_uniform(&mut self, v: Value) -> bool {
        if self.x.res.params.iter().any(|&(w, _, _)| w == v) {
            return true;
        }
        if let Some((_, kind)) = self.x.io.inputs.iter().find(|&&(w, _)| w == v) {
            return matches!(kind, Input::GroupId(_) | Input::MeshGroup);
        }
        if let Some(&(b, phi)) = self.phis.get(&v) {
            if !self.reach_is_uniform(b)
                || matches!(phi.reg, Reg::S(c) if c == crate::ir::EXEC || c == crate::ir::EXEC + 1)
            {
                return false;
            }
            let preds = &self.x.p.blocks[b].preds;
            if preds.is_empty()
                || preds.len() != phi.args.len()
                || !preds
                    .iter()
                    .all(|&q| q < b && self.reach_is_uniform(q) && self.block_branch_uniform(q))
            {
                return false;
            }
            return phi.args.iter().all(|&a| self.val_uniform(a));
        }
        let Some(&(b, idx, inst, _)) = self.defs.get(&v) else {
            return false;
        };
        if !self.reach_is_uniform(b)
            || self.x.st.guards[b][idx].is_some()
            || crate::emit::sites::Synthetic::of(&inst.machine).is_some()
        {
            return false;
        }
        let name = inst.name();
        match &inst.fields {
            Fields::Sop { src, .. } => {
                sop_opcode_whitelisted(name)
                    && inst.write(Reg::S(crate::ir::EXEC)).is_none()
                    && src.iter().copied().all(operand_well_formed)
                    && self.all_inst_reads_uniform(inst)
            }
            Fields::Smem {
                data: Some(_),
                base,
                soffset,
                ..
            } => {
                !self.has_memory_writes
                    && (name.starts_with("s_load_dword") || name.starts_with("s_buffer_load_dword"))
                    && !name.contains("store")
                    && !name.contains("atomic")
                    && operand_well_formed(*base)
                    && operand_well_formed(*soffset)
                    && self.all_inst_reads_uniform(inst)
            }
            Fields::Valu(valu) => {
                if valu.sdwa.is_some()
                    || valu.dpp.is_some()
                    || !self.exec_is_full(inst)
                    || !valu.src.iter().copied().all(operand_well_formed)
                {
                    return false;
                }
                if name == "v_cndmask_b32" || name.ends_with("_ci_u32") {
                    let Some(&Operand::Scalar { code, .. }) = valu.src.get(2) else {
                        return false;
                    };
                    let Some(m_val) = inst.read(Reg::S(code)) else {
                        return false;
                    };
                    let Some(&m_bool) = self.x.st.masks.get(&m_val) else {
                        return false;
                    };
                    if !self.bool_is_uniform(m_bool) {
                        return false;
                    }
                }
                if valu_full_overwrite_whitelisted(name) {
                    self.all_operand_reads_uniform(inst)
                } else if valu_rmw_whitelisted(name) {
                    self.all_inst_reads_uniform(inst)
                } else {
                    false
                }
            }
            Fields::Buffer {
                data: Some(_),
                addr,
                rsrc,
                soffset,
                lds: false,
                tfe: false,
                ..
            } => {
                !self.has_memory_writes
                    && self.exec_is_full(inst)
                    && matches!(
                        name,
                        "buffer_load_dword"
                            | "buffer_load_dwordx2"
                            | "buffer_load_dwordx3"
                            | "buffer_load_dwordx4"
                            | "buffer_load_format_x"
                            | "buffer_load_format_xy"
                            | "buffer_load_format_xyz"
                            | "buffer_load_format_xyzw"
                    )
                    && operand_well_formed(*addr)
                    && operand_well_formed(*rsrc)
                    && operand_well_formed(*soffset)
                    && self.all_operand_reads_uniform(inst)
            }
            _ => false,
        }
    }
}

fn dominates_in_cfg(x: &Parts<'_>, dom: usize, node: usize) -> bool {
    if dom == node {
        return true;
    }
    if dom == 0 {
        return true;
    }
    let order = crate::ir::reverse_postorder(&x.p.blocks);
    let mut index = vec![usize::MAX; x.p.blocks.len()];
    for (n, &b) in order.iter().enumerate() {
        index[b] = n;
    }
    if index[dom] == usize::MAX || index[node] == usize::MAX {
        return false;
    }
    let idom = crate::ir::idoms(&x.p.blocks, &order, &index);
    let mut cur = node;
    while cur != dom {
        let next = idom[cur];
        if next == cur || next == usize::MAX {
            return false;
        }
        cur = next;
    }
    true
}

pub(super) fn meeting(x: &Parts<'_>) -> Option<Meeting> {
    let StageIo::Ms(ms) = &x.native.io else {
        return None;
    };
    if !x.native.wave64 {
        return None;
    }
    let mut send = x.p.blocks.iter().enumerate().flat_map(|(b, blk)| {
        blk.insts
            .iter()
            .enumerate()
            .filter(|(_, i)| request(i))
            .map(move |(n, _)| (b, n))
    });
    let (send_b, send_i) = send.next()?;
    if send.next().is_some() {
        return None;
    }
    let blk = &x.p.blocks[send_b];
    let &[pred] = &blk.preds[..] else { return None };
    let before = &x.p.blocks[pred];
    let Exit::Branch { not_taken, .. } = before.exit else {
        return None;
    };
    let [.., cmp, branch] = &before.insts[..] else {
        return None;
    };
    let &[Operand::Const(128), idx] = sources(cmp, "v_cmpx_eq_u32")? else {
        return None;
    };
    if not_taken != send_b
        || branch.name() != "s_cbranch_execz"
        || before
            .insts
            .iter()
            .any(|i| matches!(i.fields, Fields::Exp { .. }))
    {
        return None;
    }
    is_flat(x, vector(cmp, idx)?)?;
    let incoming_exec =
        x.st.mask_bits(cmp.read(Reg::S(EXEC))?, cmp.read(Reg::S(EXEC + 1)))?;

    let [shift, mask, join, mov] = &blk.insts[..send_i] else {
        return None;
    };
    if mask.name() != "s_andn2_b64" {
        return None;
    }
    let &[prims, Operand::Const(140)] = sources(shift, "s_lshl_b32")? else {
        return None;
    };
    let &[a, v] = sources(join, "s_or_b32")? else {
        return None;
    };
    let &[packed] = sources(mov, "s_mov_b32")? else {
        return None;
    };
    let elected_v = scalar(join, v)?;
    let elected_p = scalar(shift, prims)?;
    if !shift
        .writes
        .iter()
        .any(|&(r, w)| r != Reg::Scc && Some(w) == scalar(join, a))
        || !join
            .writes
            .iter()
            .any(|&(r, w)| r != Reg::Scc && Some(w) == scalar(mov, packed))
        || mov.write(Reg::S(crate::ir::M0))? != blk.insts[send_i].read(Reg::S(crate::ir::M0))?
        || blk.insts[..send_i]
            .iter()
            .flat_map(|i| &i.writes)
            .any(|&(_, w)| w == elected_v || w == elected_p)
    {
        return None;
    }

    let defs: HashMap<Value, InstDef<'_>> =
        x.p.blocks
            .iter()
            .enumerate()
            .flat_map(|(b, blk)| {
                blk.insts.iter().enumerate().flat_map(move |(idx, i)| {
                    i.writes.iter().map(move |&(r, w)| (w, (b, idx, i, r)))
                })
            })
            .collect();
    let phi_blocks: HashMap<Value, usize> =
        x.p.blocks
            .iter()
            .enumerate()
            .flat_map(|(b, blk)| blk.phis.iter().map(move |phi| (phi.value, b)))
            .collect();
    let def_block = |val: Value| -> usize {
        defs.get(&val)
            .map(|d| d.0)
            .or_else(|| phi_blocks.get(&val).copied())
            .unwrap_or(0)
    };

    let (vertices, primitives, cull_out_of_range) = if let Some((raw_v, raw_p)) =
        unwrap_cull_sentinel(x, &defs, pred, send_b, mask, elected_v, elected_p, ms)
    {
        (
            peel_const_add(&defs, raw_v),
            peel_const_add(&defs, raw_p),
            true,
        )
    } else {
        (
            CountVal {
                base: elected_v,
                add: 0,
            },
            CountVal {
                base: elected_p,
                add: 0,
            },
            false,
        )
    };

    let mut prover = UniformProver::new(x, &defs);
    let group_uniform = incoming_exec == Bool::TRUE
        && prover.val_uniform(vertices.base)
        && prover.val_uniform(primitives.base);
    if !group_uniform && ms.lds_bytes != 0 {
        return None;
    }

    // Hoist to the earliest acyclic group-uniform post-dominator when possible so
    // `prims == 0` exits before vertex buffer fetches and per-vertex loops.
    let (b_v, b_p) = (def_block(vertices.base), def_block(primitives.base));
    let early_b = b_v.max(b_p);
    let at = if cull_out_of_range
        && incoming_exec == Bool::TRUE
        && early_b < pred
        && x.st.reach[early_b] == Bool::TRUE
        && dominates_in_cfg(x, b_v, early_b)
        && dominates_in_cfg(x, b_p, early_b)
        && acyclic_postdom_from_entry(x, early_b, true)
    {
        At::BlockEnd(early_b)
    } else if incoming_exec == Bool::TRUE && postdom_before_exports(x, pred) {
        At::BeforeInst(pred, before.insts.len() - 2)
    } else if acyclic_postdom_from_entry(x, pred, false) {
        At::BeforeInst(pred, before.insts.len() - 2)
    } else {
        return None;
    };

    Some(Meeting {
        at,
        vertices,
        primitives,
        incoming_exec,
        cull_out_of_range,
        group_uniform,
    })
}

impl Lower<'_> {
    fn eval_mesh_count(&mut self, c: CountVal) -> Result<V, Why> {
        let base = self.i32_of(c.base)?;
        if c.add == 0 {
            Ok(base)
        } else {
            let add = self.s.m.i32(c.add);
            Ok(self.s.m.bin(self.cur, Bin::Add, base, add))
        }
    }

    fn apply_cull_range(
        &mut self,
        v0: V,
        p0: V,
        active: Option<V>,
        mesh: super::super::shader::Mesh,
    ) -> (V, V) {
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let max_v = self.s.m.i32(mesh.max_vertices);
        let max_p = self.s.m.i32(mesh.max_primitives);
        let v_zero = self.s.m.cmp(c, pred::EQ, v0, zero);
        let p_zero = self.s.m.cmp(c, pred::EQ, p0, zero);
        let v_over = self.s.m.cmp(c, pred::IUGT, v0, max_v);
        let p_over = self.s.m.cmp(c, pred::IUGT, p0, max_p);
        let z_or = self.s.m.bin(c, Bin::Or, v_zero, p_zero);
        let o_or = self.s.m.bin(c, Bin::Or, v_over, p_over);
        let mut bad = self.s.m.bin(c, Bin::Or, z_or, o_or);
        if let Some(act) = active {
            let t = self.s.m.bool(true);
            bad = self.s.m.select(c, act, bad, t);
        }
        (
            self.s.m.select(c, bad, zero, v0),
            self.s.m.select(c, bad, zero, p0),
        )
    }

    pub(super) fn publish_mesh_counts(&mut self, m: Meeting) -> Result<(), Why> {
        let mesh = self.s.mesh.expect("mesh stage");
        let active = (m.incoming_exec != Bool::TRUE)
            .then(|| self.boolean(m.incoming_exec, self.cur))
            .transpose()?;
        let v0 = self.eval_mesh_count(m.vertices)?;
        let p0 = self.eval_mesh_count(m.primitives)?;

        let (v, p) = if m.group_uniform {
            if m.cull_out_of_range {
                self.apply_cull_range(v0, p0, active, mesh)
            } else {
                let shift = self.s.m.i32(12);
                let p_sh = self.s.m.bin(self.cur, Bin::Shl, p0, shift);
                let mut word = self.s.m.bin(self.cur, Bin::Or, p_sh, v0);
                if let Some(act) = active {
                    let zero = self.s.m.i32(0);
                    word = self.s.m.select(self.cur, act, word, zero);
                }
                self.unpack_mesh(word, mesh)
            }
        } else {
            let (v_l0, p_l0) = if m.cull_out_of_range {
                self.apply_cull_range(v0, p0, active, mesh)
            } else {
                (v0, p0)
            };
            let shift = self.s.m.i32(12);
            let p_sh = self.s.m.bin(self.cur, Bin::Shl, p_l0, shift);
            let mut word = self.s.m.bin(self.cur, Bin::Or, p_sh, v_l0);
            if !m.cull_out_of_range
                && let Some(act) = active
            {
                let zero = self.s.m.i32(0);
                word = self.s.m.select(self.cur, act, word, zero);
            }
            let zero = self.s.m.i32(0);
            let flat = self.mesh_thread();
            let leader = self.s.m.cmp(self.cur, pred::EQ, flat, zero);
            self.s.lds_dwords = self.s.lds_dwords.max(1);
            let shared = self.s.lds();
            let addr = self.s.m.element(self.cur, shared, zero);
            let at = self.begin_guarded(Some(leader));
            self.s.m.store(self.cur, addr, word);
            self.end_guarded(at, &[]);
            self.group_sync(self.cur);
            let packed = self.s.m.load(self.cur, addr);
            self.unpack_mesh(packed, mesh)
        };

        self.mesh_counts = Some((v, p));
        let nonconst =
            !matches!(self.s.m.int_value(v), Some(0)) && !matches!(self.s.m.int_value(p), Some(0));
        self.write_mesh_counts(mesh, v, p, nonconst);
        Ok(())
    }
}
