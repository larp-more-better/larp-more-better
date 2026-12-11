//! [`FOLD`](super::FOLD): monotone guarded-demand simplification of `select`
//! chains and `and` guards (`Module::simplify_guarded_uses`, `W10-PR3887`).
//!
//! A value's demand is two small sets of `i1` values: those known `true` and
//! those known `false` in every lane where the value is read. Using a monotone
//! lattice instead of a single-polar domain preserves facts when a `select`
//! is reached both as the false arm of another `select` and unguarded.
//!
//! Transfer, from a demand `d = (T, F)`:
//! - `select(c, t, f)`: `c` gets `d`; `t` gets `(T + conj(c), F)`; `f` gets
//!   `(T, F + disj(c))`, where `conj` splits an `and` tree into its leaves and
//!   `disj` an `or` tree. When `d` already says which way `c` goes, only that
//!   arm is read, with `d`, and `c` gets nothing known.
//! - `and(a, b)` (`i1`): `a` gets `d`, `b` gets `(T + conj(a), F)` (operands
//!   in id order) when `b` passes the bounded poison-free cone check.
//! - a phi: the facts whose definition strictly dominates the phi's block
//!   (`gb != b`), on every incoming value.
//! - a pure per-lane operation that cannot trap or touch neighbor lanes: `d` on
//!   every operand; any other: nothing.
//!
//! Every transfer only adds facts up to [`MAX_SET`], computing a sound,
//! deterministic post-fixpoint (work-list order matters only when [`MAX_SET`]
//! saturates, and termination is guaranteed because each value's demand strictly
//! shrinks).

use super::super::{Bin, Cast, Func, Module, Op, Term, TypeDef, V, for_each_operand};
use super::{Effect, dominates, map_operands};

const MAX_SET: usize = 8;

/// Small sorted set of `i1` instruction ids; an insert into a full set is
/// dropped (fewer facts: still exact).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Set {
    items: [u32; MAX_SET],
    len: u8,
}

impl Set {
    const EMPTY: Self = Self {
        items: [0; MAX_SET],
        len: 0,
    };

    fn as_slice(&self) -> &[u32] {
        &self.items[..self.len as usize]
    }

    fn contains(&self, id: u32) -> bool {
        self.as_slice().binary_search(&id).is_ok()
    }

    fn insert(&mut self, id: u32) {
        if let Err(pos) = self.as_slice().binary_search(&id)
            && (self.len as usize) < MAX_SET
        {
            let len = self.len as usize;
            self.items.copy_within(pos..len, pos + 1);
            self.items[pos] = id;
            self.len += 1;
        }
    }

    /// The leaves of `v`'s tree of `bin` (`and` or `or`), at most 8 deep.
    fn leaves(insts: &[super::super::Inst], v: V, bin: Bin) -> Self {
        let mut out = Self::EMPTY;
        let mut stack = [(v, 8u8); 16];
        let mut sp = 1usize;
        while sp > 0 {
            sp -= 1;
            let (cur, depth) = stack[sp];
            let V::Inst(id) = cur else { continue };
            match insts[id as usize].op {
                Op::Bin(b, x, y) if b == bin && depth > 0 && sp + 2 <= stack.len() => {
                    stack[sp] = (y, depth - 1);
                    stack[sp + 1] = (x, depth - 1);
                    sp += 2;
                }
                _ => out.insert(id),
            }
        }
        out
    }

    fn intersect(self, other: Self) -> Self {
        let mut out = Self::EMPTY;
        for &id in self.as_slice() {
            if other.contains(id) {
                out.items[out.len as usize] = id;
                out.len += 1;
            }
        }
        out
    }

    fn union(mut self, other: Self) -> Self {
        for &id in other.as_slice() {
            self.insert(id);
        }
        self
    }

    fn filter_dom(self, def_block: &[usize], idom: &[usize], b: usize) -> Self {
        let mut out = Self::EMPTY;
        for &id in self.as_slice() {
            let gb = def_block[id as usize];
            if gb != usize::MAX && gb != b && dominates(idom, gb, b) {
                out.items[out.len as usize] = id;
                out.len += 1;
            }
        }
        out
    }
}

/// What is known where a value is read: `None` = not read at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Facts {
    t: Set,
    f: Set,
}

impl Facts {
    const NONE: Self = Self {
        t: Set::EMPTY,
        f: Set::EMPTY,
    };

    fn known(&self) -> bool {
        self.t.len > 0 || self.f.len > 0
    }
}

fn join(a: Option<Facts>, b: Facts) -> Facts {
    match a {
        None => b,
        Some(a) => Facts {
            t: a.t.intersect(b.t),
            f: a.f.intersect(b.f),
        },
    }
}

type Insts = [super::super::Inst];

fn implied_true(insts: &Insts, v: V, s: &Set, depth: u8) -> bool {
    let V::Inst(id) = v else { return false };
    if s.contains(id) {
        return true;
    }
    if depth == 0 {
        return false;
    }
    match insts[id as usize].op {
        Op::Bin(Bin::And, a, b) => {
            implied_true(insts, a, s, depth - 1) && implied_true(insts, b, s, depth - 1)
        }
        Op::Bin(Bin::Or, a, b) => {
            implied_true(insts, a, s, depth - 1) || implied_true(insts, b, s, depth - 1)
        }
        _ => false,
    }
}

/// `v` is false: one of its `and` leaves is a known-false value, all of its
/// `or` leaves are, or it is `xor(x, true)` with `x` known true.
fn implied_false(m: &Module, v: V, d: &Facts, depth: u8) -> bool {
    let V::Inst(id) = v else { return false };
    if d.f.contains(id) {
        return true;
    }
    if depth == 0 {
        return false;
    }
    let inst = &m.insts[id as usize];
    match inst.op {
        Op::Bin(Bin::And, a, b) => {
            implied_false(m, a, d, depth - 1) || implied_false(m, b, d, depth - 1)
        }
        Op::Bin(Bin::Or, a, b) => {
            implied_false(m, a, d, depth - 1) && implied_false(m, b, d, depth - 1)
        }
        Op::Bin(Bin::Xor, a, b) if matches!(m.types[inst.ty.0 as usize], TypeDef::Int(1)) => {
            let is_true = |x: V| match x {
                V::Const(c) => matches!(
                    m.consts.get(c as usize),
                    Some((t, super::super::Const::Int(k)))
                        if matches!(m.types[t.0 as usize], TypeDef::Int(1)) && (*k & 1) != 0
                ),
                _ => false,
            };
            (is_true(b) && implied_true(&m.insts, a, &d.t, depth - 1))
                || (is_true(a) && implied_true(&m.insts, b, &d.t, depth - 1))
        }
        _ => false,
    }
}

fn implied_cond(m: &Module, c: V, d: &Facts) -> Option<bool> {
    if !d.known() {
        return None;
    }
    if implied_true(&m.insts, c, &d.t, 8) {
        Some(true)
    } else if implied_false(m, c, d, 8) {
        Some(false)
    } else {
        None
    }
}

/// `c` itself first (a set that is full keeps it), then its leaves.
fn atoms(insts: &Insts, c: V, bin: Bin) -> Set {
    let mut s = Set::EMPTY;
    if let V::Inst(id) = c {
        s.insert(id);
    }
    s.union(Set::leaves(insts, c, bin))
}

fn arm_true(insts: &Insts, d: Facts, c: V) -> Facts {
    Facts {
        t: d.t.union(atoms(insts, c, Bin::And)),
        f: d.f,
    }
}

fn arm_false(insts: &Insts, d: Facts, c: V) -> Facts {
    Facts {
        t: d.t,
        f: d.f.union(atoms(insts, c, Bin::Or)),
    }
}

fn is_i1_and(m: &Module, i: u32) -> Option<(V, V)> {
    match m.insts[i as usize].op {
        Op::Bin(Bin::And, a, b)
            if matches!(m.types[m.insts[i as usize].ty.0 as usize], TypeDef::Int(1)) =>
        {
            Some((a, b))
        }
        _ => None,
    }
}

fn can_propagate(m: &Module, funcs: &[Func], effects: &[Effect], i: u32) -> bool {
    let inst = &m.insts[i as usize];
    match &inst.op {
        Op::Bin(op, _, _) => match m.types[inst.ty.0 as usize] {
            TypeDef::Float | TypeDef::Double => {
                matches!(op, Bin::Add | Bin::Sub | Bin::Mul | Bin::SDiv | Bin::URem)
            }
            TypeDef::Int(_) => {
                matches!(op, Bin::Add | Bin::Sub | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
            }
            _ => false,
        },
        Op::Cast(cast, _) => matches!(
            cast,
            Cast::Trunc | Cast::ZExt | Cast::SExt | Cast::UiToFp | Cast::SiToFp | Cast::Bitcast
        ),
        Op::Cmp(..) | Op::Extract(..) | Op::Select(..) => true,
        Op::Call(f, args) => {
            if effects[*f as usize] != Effect::Pure {
                return false;
            }
            let name = funcs[*f as usize].name.as_str();
            let name = name.strip_prefix("dx.op.").unwrap_or(name);
            m.is_speculatable_pure_call(name, args)
        }
        _ => false,
    }
}

fn is_poison_free_cone(m: &Module, effects: &[Effect], v: V, depth: u8) -> bool {
    match v {
        V::Global(_) | V::Func(_) => true,
        V::Const(c) => {
            !matches!(m.consts.get(c as usize), Some((_, super::super::Const::Undef)) | None)
        }
        V::Inst(id) => {
            if depth == 0 {
                return false;
            }
            let inst = &m.insts[id as usize];
            match &inst.op {
                Op::Load(_) => true,
                Op::Call(f, _) if effects[*f as usize] == Effect::Reads => true,
                _ if can_propagate(m, &m.funcs, effects, id) => {
                    let mut ok = true;
                    for_each_operand(&inst.op, |op_v| {
                        if ok {
                            ok = is_poison_free_cone(m, effects, op_v, depth - 1);
                        }
                    });
                    ok
                }
                _ => false,
            }
        }
    }
}

impl Module {
    /// Monotone guarded-demand simplification over `select` chains and `and` guards.
    pub(super) fn simplify_guarded_uses(&mut self) -> bool {
        if self.blocks.is_empty() || self.insts.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let effects = self.effects();
        let mut def_block = vec![usize::MAX; self.insts.len()];
        for &b in &tree.order {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                def_block[i as usize] = b;
            }
        }

        let mut demand: Vec<Option<Facts>> = vec![None; self.insts.len()];
        let mut in_work = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let push = |demand: &mut [Option<Facts>],
                    in_work: &mut [bool],
                    work: &mut Vec<u32>,
                    v: V,
                    d: Facts| {
            if let V::Inst(idx) = v {
                let u = idx as usize;
                if def_block[u] != usize::MAX {
                    let merged = join(demand[u], d);
                    if Some(merged) != demand[u] {
                        demand[u] = Some(merged);
                        if !in_work[u] {
                            in_work[u] = true;
                            work.push(idx);
                        }
                    }
                }
            }
        };

        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                if self.has_effect(&effects, i) {
                    push(&mut demand, &mut in_work, &mut work, V::Inst(i), Facts::NONE);
                }
            }
            if let Some(Term::CondBr(c, ..)) = self.blocks[b].term {
                push(&mut demand, &mut in_work, &mut work, c, Facts::NONE);
            }
        }

        while let Some(i) = work.pop() {
            in_work[i as usize] = false;
            let Some(d) = demand[i as usize] else { continue };
            if let Some((a, b)) = is_i1_and(self, i) {
                let (first, second) = if a <= b { (a, b) } else { (b, a) };
                push(&mut demand, &mut in_work, &mut work, first, d);
                let sd = if is_poison_free_cone(self, &effects, second, 8) {
                    arm_true(&self.insts, d, first)
                } else {
                    d
                };
                push(&mut demand, &mut in_work, &mut work, second, sd);
                continue;
            }
            match &self.insts[i as usize].op {
                &Op::Select(c, t, f) => {
                    if let Some(want) = implied_cond(self, c, &d) {
                        push(&mut demand, &mut in_work, &mut work, c, Facts::NONE);
                        push(&mut demand, &mut in_work, &mut work, if want { t } else { f }, d);
                    } else {
                        push(&mut demand, &mut in_work, &mut work, c, d);
                        let td = arm_true(&self.insts, d, c);
                        let fd = arm_false(&self.insts, d, c);
                        push(&mut demand, &mut in_work, &mut work, t, td);
                        push(&mut demand, &mut in_work, &mut work, f, fd);
                    }
                }
                Op::Phi(inc) => {
                    let pb = def_block[i as usize];
                    let prop = Facts {
                        t: d.t.filter_dom(&def_block, &tree.idom, pb),
                        f: d.f.filter_dom(&def_block, &tree.idom, pb),
                    };
                    for &(v, _) in inc {
                        push(&mut demand, &mut in_work, &mut work, v, prop);
                    }
                }
                op => {
                    let prop = if can_propagate(self, &self.funcs, &effects, i) {
                        d
                    } else {
                        Facts::NONE
                    };
                    for_each_operand(op, |v| {
                        push(&mut demand, &mut in_work, &mut work, v, prop);
                    });
                }
            }
        }

        let (true_k, false_k) = (self.bool(true), self.bool(false));
        let subst = |m: &Module, mut v: V, d: &Facts| -> V {
            if !d.known() {
                return v;
            }
            while let V::Inst(s) = v
                && let Op::Select(c, t, f) = m.insts[s as usize].op
                && let Some(want) = implied_cond(m, c, d)
            {
                v = if want { t } else { f };
            }
            match implied_cond(m, v, d) {
                Some(true) => true_k,
                Some(false) => false_k,
                None => v,
            }
        };
        let mut changed = false;

        // Phis first, then bodies in reverse dominator order and reverse
        // instruction order: every consumer reads a select's operands before
        // that select is rewritten.
        for &b in &tree.order {
            for n in 0..self.blocks[b].phis.len() {
                let p = self.blocks[b].phis[n];
                let Some(d) = demand[p as usize] else { continue };
                let pd = Facts {
                    t: d.t.filter_dom(&def_block, &tree.idom, b),
                    f: d.f.filter_dom(&def_block, &tree.idom, b),
                };
                if !pd.known() {
                    continue;
                }
                let Op::Phi(ref inc) = self.insts[p as usize].op else {
                    continue;
                };
                let mut updated: Option<Vec<(V, usize)>> = None;
                for (idx, &(v, _)) in inc.iter().enumerate() {
                    let nv = subst(self, v, &pd);
                    if nv != v {
                        updated.get_or_insert_with(|| inc.clone())[idx].0 = nv;
                    }
                }
                if let Some(buf) = updated {
                    self.insts[p as usize].op = Op::Phi(buf);
                    changed = true;
                }
            }
        }

        for &b in tree.order.iter().rev() {
            for n in (0..self.blocks[b].body.len()).rev() {
                let i = self.blocks[b].body[n];
                let Some(d) = demand[i as usize] else { continue };
                if let Some((a, b2)) = is_i1_and(self, i) {
                    let (a_first, first, second) =
                        if a <= b2 { (true, a, b2) } else { (false, b2, a) };
                    let sd = if is_poison_free_cone(self, &effects, second, 8) {
                        arm_true(&self.insts, d, first)
                    } else {
                        d
                    };
                    let nfirst = subst(self, first, &d);
                    let nsecond = subst(self, second, &sd);
                    let (na, nb) = if a_first {
                        (nfirst, nsecond)
                    } else {
                        (nsecond, nfirst)
                    };
                    if (na, nb) != (a, b2) {
                        self.insts[i as usize].op = Op::Bin(Bin::And, na, nb);
                        changed = true;
                    }
                    continue;
                }
                match self.insts[i as usize].op {
                    Op::Select(c, t, f) => {
                        if implied_cond(self, c, &d).is_some() {
                            // Every live consumer unwraps `i` directly.
                            continue;
                        }
                        let td = arm_true(&self.insts, d, c);
                        let fd = arm_false(&self.insts, d, c);
                        let nc = subst(self, c, &d);
                        let nt = subst(self, t, &td);
                        let nf = subst(self, f, &fd);
                        if (nc, nt, nf) != (c, t, f) {
                            self.insts[i as usize].op = Op::Select(nc, nt, nf);
                            changed = true;
                        }
                    }
                    _ => {
                        if !d.known() || !can_propagate(self, &self.funcs, &effects, i) {
                            continue;
                        }
                        let mut op = self.insts[i as usize].op.clone();
                        let mut inst_changed = false;
                        map_operands(&mut op, |v| {
                            let nv = subst(self, v, &d);
                            inst_changed |= nv != v;
                            nv
                        });
                        if inst_changed {
                            self.insts[i as usize].op = op;
                            changed = true;
                        }
                    }
                }
            }
        }
        changed
    }
}

#[cfg(test)]
mod pr3887_guarded_facts_tests {
    use super::super::*;
    use crate::emit::{w10_pr3887_enabled, with_w10_pr3883, with_w10_pr3887};

    struct Kit {
        m: Module,
        b: usize,
        reads: V,
        writes: V,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit { m, b, reads, writes }
    }

    fn select_operands(m: &Module, v: V) -> Option<(V, V, V)> {
        let V::Inst(i) = v else { return None };
        match m.insts.get(i as usize)?.op {
            Op::Select(c, t, f) => Some((c, t, f)),
            _ => None,
        }
    }

    fn build_chain_module() -> (Module, usize) {
        let Kit { mut m, b, reads, writes } = kit();
        let (i32t, f32t) = (m.int(32), m.float());
        let (z, k1, k2, k3, k4, k5, k6, k7) = (
            m.i32(0),
            m.i32(1),
            m.i32(2),
            m.i32(3),
            m.i32(4),
            m.i32(5),
            m.i32(6),
            m.i32(7),
        );
        let r0 = m.call(b, reads, vec![z, k1]);
        let r1 = m.call(b, reads, vec![z, k2]);
        let r2 = m.call(b, reads, vec![z, k3]);
        let old1 = m.call(b, reads, vec![z, k4]);
        let old2 = m.call(b, reads, vec![z, k5]);
        let x1 = m.call(b, reads, vec![z, k6]);
        let x2 = m.call(b, reads, vec![z, k7]);

        let c0 = m.cmp(b, pred::NE, r0, z);
        let c1 = m.cmp(b, pred::NE, r1, z);
        let c2 = m.cmp(b, pred::NE, r2, z);
        let vcc = m.cmp(b, pred::IUGT, x1, x2);
        let g1 = m.bin(b, Bin::And, c0, c1);
        let g2_tail = m.bin(b, Bin::And, c1, c2);
        let g2 = m.bin(b, Bin::And, c0, g2_tail);

        let f1 = m.cast(b, Cast::Bitcast, x1, f32t);
        let f2 = m.cast(b, Cast::Bitcast, x2, f32t);
        let f1_i = m.cast(b, Cast::Bitcast, f1, i32t);
        let s1 = m.select(b, g1, f1_i, old1);

        let s1_f = m.cast(b, Cast::Bitcast, s1, f32t);
        let sum = m.bin(b, Bin::Add, s1_f, f2);
        let sum_i = m.cast(b, Cast::Bitcast, sum, i32t);
        let prod = m.bin(b, Bin::Mul, sum, f2);
        let prod_i = m.cast(b, Cast::Bitcast, prod, i32t);
        let out_branch = m.select(b, vcc, prod_i, sum_i);
        let out = m.select(b, g2, out_branch, old2);

        m.call(b, writes, vec![out, z]);
        m.terminate(b, Term::Ret);
        (m, b)
    }

    #[test]
    fn w10_pr3887_default_off_is_bit_identical_and_on_unwraps_chains() {
        assert!(!w10_pr3887_enabled(), "W10-PR3887 must default OFF");

        let (mut m_def, b_def) = build_chain_module();
        m_def.optimise(FOLD | REUSE | DEAD);
        let bytes_def = m_def.write();
        let selects_def = m_def.blocks[b_def]
            .body
            .iter()
            .filter(|&&i| matches!(m_def.insts[i as usize].op, Op::Select(..)))
            .count();
        assert_eq!(selects_def, 3, "default OFF must leave inner s1 select guarded");

        let (mut m_off, _) = build_chain_module();
        with_w10_pr3887(false, || m_off.optimise(FOLD | REUSE | DEAD));
        assert_eq!(bytes_def, m_off.write(), "default must match explicit W10-PR3887=false");

        let (mut m_on, b_on) = build_chain_module();
        with_w10_pr3887(true, || {
            with_w10_pr3883(true, || m_on.optimise(FOLD | REUSE | DEAD));
        });
        let selects_on = m_on.blocks[b_on]
            .body
            .iter()
            .filter(|&&i| matches!(m_on.insts[i as usize].op, Op::Select(..)))
            .count();
        assert_eq!(selects_on, 2, "W10-PR3887 ON must unwrap s1 under g2 = c0 & (c1 & c2)");
        m_on.write();
    }

    #[test]
    fn guard_facts_monotone_demand_negative_controls_and_overflow_soundness() {
        // 1. Monotone demand keeps true-arm guard after false-arm use.
        let Kit { mut m, b, reads, writes } = kit();
        let (z, k1, k2, k3, k4, k5, k6, k7) = (
            m.i32(0),
            m.i32(1),
            m.i32(2),
            m.i32(3),
            m.i32(4),
            m.i32(5),
            m.i32(6),
            m.i32(7),
        );
        let r0 = m.call(b, reads, vec![z, k1]);
        let r1 = m.call(b, reads, vec![z, k2]);
        let a = m.call(b, reads, vec![z, k3]);
        let oa = m.call(b, reads, vec![z, k4]);
        let old = m.call(b, reads, vec![z, k5]);
        let y = m.call(b, reads, vec![z, k6]);
        let g0 = m.cmp(b, pred::NE, r0, z);
        let g1 = m.cmp(b, pred::NE, r1, z);
        let inner = m.select(b, g0, a, oa);
        let x = m.bin(b, Bin::Add, inner, k7);
        let s0 = m.select(b, g0, x, old);
        let s1 = m.select(b, g1, y, s0);
        m.call(b, writes, vec![s0, z]);
        m.call(b, writes, vec![s1, k1]);
        m.terminate(b, Term::Ret);
        with_w10_pr3887(true, || m.optimise(FOLD | REUSE | DEAD));
        m.write();
        let selects = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Select(..)))
            .count();
        assert_eq!(selects, 2);

        // 2. Negative controls: integer UDiv/SDiv/URem, wave ops, memory reads,
        //    screen derivatives (opcodes 83..=86), and narrowed false-arm stay guarded,
        //    while pure FAbs (opcode 6) and float SDiv unwrap!
        let Kit { mut m, b, reads, writes } = kit();
        let (i32t, f32t) = (m.int(32), m.float());
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let wave_sum = m.function("dx.op.waveActiveAllOp.i32", fty, Some(Attr::NoUnwind), false);
        let unary_fty = m.func_ty(f32t, vec![i32t, f32t]);
        m.ptr(unary_fty);
        let unary_f32 = m.function("dx.op.unary.f32", unary_fty, Some(Attr::ReadNone), false);

        let (z, k1, k2, k3, k4) = (m.i32(0), m.i32(1), m.i32(2), m.i32(3), m.i32(4));
        let r0 = m.call(b, reads, vec![z, k1]);
        let r1 = m.call(b, reads, vec![z, k2]);
        let d = m.call(b, reads, vec![z, k3]);
        let old = m.call(b, reads, vec![z, k4]);
        let g1 = m.cmp(b, pred::NE, r0, z);
        let c2 = m.cmp(b, pred::NE, r1, z);
        let g2 = m.bin(b, Bin::And, g1, c2);

        let safe_udiv = m.select(b, g1, d, k1);
        let q_u = m.bin(b, Bin::UDiv, r1, safe_udiv);
        let out_udiv = m.select(b, g1, q_u, old);

        let safe_sdiv = m.select(b, g1, d, k2);
        let q_s = m.bin(b, Bin::SDiv, r1, safe_sdiv);
        let out_sdiv = m.select(b, g1, q_s, old);

        let lane_in = m.select(b, g1, d, z);
        let wsum = m.call(b, wave_sum, vec![k1, lane_in]);
        let out_wave = m.select(b, g1, wsum, old);

        let safe_idx = m.select(b, g1, d, k3);
        let loaded = m.call(b, reads, vec![safe_idx, k1]);
        let out_load = m.select(b, g1, loaded, old);

        let outer_g1 = m.select(b, g1, d, old);
        let out_narrow_f = m.select(b, g2, r1, outer_g1);

        let d_f = m.cast(b, Cast::Bitcast, d, f32t);
        let one_f = m.f32(1.0f32.to_bits());
        let deriv_op = m.i32(83);
        let deriv_in = m.select(b, g1, d_f, one_f);
        let dv = m.call(b, unary_f32, vec![deriv_op, deriv_in]);
        let fabs_op = m.i32(6);
        let fabs_in = m.select(b, g1, d_f, one_f);
        let fv = m.call(b, unary_f32, vec![fabs_op, fabs_in]);
        let fdiv_in = m.select(b, g1, d_f, one_f);
        let fdv = m.bin(b, Bin::SDiv, one_f, fdiv_in);
        let fmix1 = m.bin(b, Bin::Add, dv, fv);
        let fmix = m.bin(b, Bin::Add, fmix1, fdv);
        let fmix_i = m.cast(b, Cast::Bitcast, fmix, i32t);
        let out_fp = m.select(b, g1, fmix_i, old);

        let total = [out_udiv, out_sdiv, out_wave, out_load, out_narrow_f, out_fp]
            .into_iter()
            .reduce(|acc, v| m.bin(b, Bin::Add, acc, v))
            .unwrap();
        m.call(b, writes, vec![total, z]);
        m.terminate(b, Term::Ret);
        with_w10_pr3887(true, || m.optimise(FOLD | REUSE | DEAD));

        let live_sels: Vec<V> = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Select(..)))
            .map(|&i| V::Inst(i))
            .collect();
        for must_keep in [safe_udiv, safe_sdiv, lane_in, safe_idx, outer_g1, deriv_in] {
            assert!(live_sels.contains(&must_keep), "must preserve {must_keep:?}");
        }
        assert!(!live_sels.contains(&fabs_in), "FAbs must unwrap guarded operand");
        assert!(!live_sels.contains(&fdiv_in), "float SDiv must unwrap guarded operand");
        m.write();
    }

    #[test]
    fn guarded_demand_backedge_poison_cone_xor_or_and_max_set() {
        // 1. Same-block loop header condition must NOT unwrap back-edge select.
        let Kit { mut m, b, reads, writes } = kit();
        let i32t = m.int(32);
        let (z, k1, k2, k3) = (m.i32(0), m.i32(1), m.i32(2), m.i32(3));
        let init_v = m.call(b, reads, vec![z, k1]);
        let a = m.call(b, reads, vec![z, k2]);
        let b_val = m.call(b, reads, vec![z, k3]);
        let (head, latch, exit) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(b, Term::Br(head));
        let p = m.phi(head, i32t);
        let step = m.call(head, reads, vec![k1, z]);
        let c = m.cmp(head, pred::NE, step, z);
        m.terminate(head, Term::CondBr(c, latch, exit));
        let v = m.select(latch, c, a, b_val);
        m.terminate(latch, Term::Br(head));
        m.set_phi(p, vec![(init_v, b), (v, latch)]);
        let out = m.select(exit, c, p, k3);
        m.call(exit, writes, vec![out, z]);
        m.terminate(exit, Term::Ret);
        with_w10_pr3887(true, || m.optimise(FOLD | DEAD));
        let V::Inst(pid) = p else { unreachable!() };
        let Op::Phi(ref inc) = m.insts[pid as usize].op else { panic!() };
        assert!(inc.iter().any(|&(val, from)| from == latch && val == v));

        // 2. Poison cone (`and(g, cmp(shl(1, select(g, r1, 0)), 0))`) keeps inner select.
        let Kit { mut m, b, reads, writes } = kit();
        let (z, k1, k2) = (m.i32(0), m.i32(1), m.i32(2));
        let r0 = m.call(b, reads, vec![z, k1]);
        let r1 = m.call(b, reads, vec![z, k2]);
        let g = m.cmp(b, pred::NE, r0, z);
        let inner = m.select(b, g, r1, z);
        let shifted = m.bin(b, Bin::Shl, k1, inner);
        let rhs = m.cmp(b, pred::NE, shifted, z);
        let cond = m.bin(b, Bin::And, g, rhs);
        let (t_blk, f_blk) = (m.new_block(), m.new_block());
        m.terminate(b, Term::CondBr(cond, t_blk, f_blk));
        m.call(t_blk, writes, vec![k1, z]);
        m.terminate(t_blk, Term::Ret);
        m.call(f_blk, writes, vec![z, z]);
        m.terminate(f_blk, Term::Ret);
        with_w10_pr3887(true, || m.optimise(FOLD | DEAD));
        assert!(m.blocks[b].body.iter().any(|&i| matches!(m.insts[i as usize].op, Op::Select(..))));

        // 3. `xor(g, true)` true-arm and `or(g, h)` false-arm + `MAX_SET = 8` overflow cap.
        let Kit { mut m, b, reads, writes } = kit();
        let z = m.i32(0);
        let (k1, k2, k3, k4, k5) = (m.i32(1), m.i32(2), m.i32(3), m.i32(4), m.i32(5));
        let ra = m.call(b, reads, vec![z, k1]);
        let rb = m.call(b, reads, vec![z, k2]);
        let va = m.call(b, reads, vec![z, k3]);
        let vb = m.call(b, reads, vec![z, k4]);
        let old = m.call(b, reads, vec![z, k5]);
        let g = m.cmp(b, pred::NE, ra, z);
        let h = m.cmp(b, pred::NE, rb, z);
        let bt = m.bool(true);
        let neg_g = m.bin(b, Bin::Xor, g, bt);
        let inner1 = m.select(b, neg_g, va, vb);
        let s1 = m.select(b, g, inner1, old);
        let or_gh = m.bin(b, Bin::Or, g, h);
        let inner2 = m.select(b, g, va, vb);
        let s2 = m.select(b, or_gh, old, inner2);
        let sum = m.bin(b, Bin::Add, s1, s2);
        m.call(b, writes, vec![sum, z]);
        m.terminate(b, Term::Ret);
        // Run without FOLD_IDENT `(c ^ 1)` select flip so `simplify_guarded_uses` directly tests `xor(g, true)`.
        with_w10_pr3887(true, || m.optimise(FOLD | DEAD));
        assert_eq!(select_operands(&m, s1), Some((g, vb, old)));
        assert_eq!(select_operands(&m, s2), Some((or_gh, old, vb)));

        // 4. `MAX_SET = 8` saturation drops 10th predicate conservatively while keeping 1st.
        let Kit { mut m, b, reads, writes } = kit();
        let z = m.i32(0);
        let preds: Vec<V> = (1..=10)
            .map(|k| {
                let kk = m.i32(k);
                let r = m.call(b, reads, vec![z, kk]);
                m.cmp(b, pred::NE, r, z)
            })
            .collect();
        let vals: Vec<V> = (20..=33)
            .map(|k| {
                let kk = m.i32(k);
                m.call(b, reads, vec![z, kk])
            })
            .collect();
        let inner_kept = m.select(b, preds[0], vals[0], vals[1]);
        let inner_over = m.select(b, preds[9], vals[2], vals[3]);
        let leaf = m.bin(b, Bin::Add, inner_kept, inner_over);
        let mut cur = leaf;
        for i in (0..10).rev() {
            cur = m.select(b, preds[i], cur, vals[4 + i]);
        }
        m.call(b, writes, vec![cur, z]);
        m.terminate(b, Term::Ret);
        with_w10_pr3887(true, || m.optimise(FOLD | REUSE | DEAD));
        let live: Vec<V> = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Select(..)))
            .map(|&i| V::Inst(i))
            .collect();
        assert!(!live.contains(&inner_kept));
        assert!(live.contains(&inner_over));
    }
}
