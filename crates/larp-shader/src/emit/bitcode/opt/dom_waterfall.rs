//! Selective safe `#3145` extraction (`W9-PR3145-SEL`, default OFF in Bank 0,
//! Bank-1 second-bank PSO toggleable):
//! 1. `DOM_LOADS` (`dom_raw_srv_loads`): cross-block dominated raw SRV
//!    `rawBufferLoad` reuse across unbroken read-only memory regions.
//! 2. `collapse_invariant_wave_waterfalls` hardened with `ReVIctory 0a66c9578a`'s
//!    divergent-uniform-heap-handle guard (backed by sound `#1635` `wave_uniform`).
//! 3. `dedup_barriers`: drops redundant adjacent `dx.op.barrier` calls.
//!
//! Strictly excludes `hoist_heap_handles`, `hoist_loop_invariant`, `WIDE`,
//! `rewrite_interval_scan_loops`, and unpatched `#3145` `wave_uniform_set`.

use super::*;

impl Module {
    fn barrier_mode(&self, inst_idx: u32) -> Option<u32> {
        let Op::Call(f, args) = &self.insts[inst_idx as usize].op else {
            return None;
        };
        if self.funcs[*f as usize].name == "dx.op.barrier"
            && let Some(&mode) = args.get(1)
            && let Some((_, bits)) = self.int_k(mode)
        {
            return Some(bits as u32);
        }
        None
    }

    /// Drops redundant back-to-back `dx.op.barrier` calls within a block when no
    /// memory read or write stands between them and one barrier's fence flags cover the other.
    pub(super) fn dedup_barriers(&mut self) {
        let effects = self.effects();
        for b in 0..self.blocks.len() {
            if self.blocks[b].body.len() < 2 {
                continue;
            }
            let mut body = std::mem::take(&mut self.blocks[b].body);
            let mut keep = vec![true; body.len()];
            let mut last: Option<(usize, u32)> = None;
            let mut changed = false;
            for (pos, &inst_idx) in body.iter().enumerate() {
                if let Some(mode) = self.barrier_mode(inst_idx) {
                    if let Some((prev_pos, prev_mode)) = last {
                        if (prev_mode & mode) == mode {
                            keep[pos] = false;
                            changed = true;
                        } else if (prev_mode & mode) == prev_mode {
                            keep[prev_pos] = false;
                            last = Some((pos, mode));
                            changed = true;
                        } else {
                            last = Some((pos, mode));
                        }
                    } else {
                        last = Some((pos, mode));
                    }
                } else {
                    let sync_break = match &self.insts[inst_idx as usize].op {
                        Op::Load(..) | Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                        Op::Call(..) => {
                            let name = match &self.insts[inst_idx as usize].op {
                                Op::Call(f, _) => &self.funcs[*f as usize].name,
                                _ => "",
                            };
                            name == "dx.op.barrier"
                                || matches!(
                                    self.class(&effects, inst_idx),
                                    Effect::Reads | Effect::Writes
                                )
                        }
                        _ => false,
                    };
                    if sync_break {
                        last = None;
                    }
                }
            }
            if changed {
                let mut k = 0;
                body.retain(|_| {
                    let r = keep[k];
                    k += 1;
                    r
                });
            }
            self.blocks[b].body = body;
        }
    }

    /// Assigns each block an entry memory-region ID for `DOM_LOADS`: a block
    /// inherits its predecessors' exit region only when every predecessor ends
    /// in the exact same region (so loop headers and joins after any write start
    /// a fresh region).
    fn memory_regions(&self, tree: &Tree, effects: &[Effect]) -> Vec<usize> {
        let n = self.blocks.len();
        let mut entry: Vec<_> = (0..n).collect();
        let mut exit = vec![None; n];
        for &b in &tree.order {
            if let Some((&p, rest)) = tree.preds[b].split_first()
                && let Some(region) = exit[p]
                && rest.iter().all(|&p| exit[p] == Some(region))
            {
                entry[b] = region;
            }
            exit[b] = Some(
                self.blocks[b]
                    .body
                    .iter()
                    .rev()
                    .find(|&&i| self.class(effects, i) == Effect::Writes)
                    .map_or(entry[b], |&i| n + i as usize),
            );
        }
        entry
    }

    /// For a raw-buffer SRV `dx.op.rawBufferLoad.*` (`ResourceProperties` kind
    /// `11`, no UAV/coherent/ROV flags), returns `(func, args, source_handle)`.
    fn raw_srv_load(&self, i: u32) -> Option<(u32, &[V], V)> {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        if !self.funcs[*f as usize].name.starts_with("dx.op.rawBufferLoad.") {
            return None;
        }
        let V::Inst(handle) = *args.get(1)? else {
            return None;
        };
        let Op::Call(annotate, a) = &self.insts[handle as usize].op else {
            return None;
        };
        if self.funcs[*annotate as usize].name != "dx.op.annotateHandle" {
            return None;
        }
        let V::Const(props) = *a.get(2)? else {
            return None;
        };
        let Const::Aggregate(words) = &self.consts[props as usize].1 else {
            return None;
        };
        let src = *a.get(1)?;
        (self.int_k(V::Const(*words.first()?)) == Some((32, 11)))
            .then_some((*f, args.as_slice(), src))
    }

    /// Cross-block dominated raw SRV `rawBufferLoad` reuse across unbroken
    /// read-only memory regions (`DOM_LOADS`).
    pub(super) fn dom_raw_srv_loads(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let effects = self.effects();
        let tree = self.dominator_tree();
        let entry_region = self.memory_regions(&tree, &effects);
        let n = self.blocks.len();
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut changed = false;

        let mut known: FxHashMap<(usize, u32, Vec<V>), V> = FxHashMap::default();
        let mut undo: Vec<(usize, u32, Vec<V>)> = Vec::new();

        enum Step {
            Enter(usize),
            Leave(usize),
        }
        let mut steps = vec![Step::Enter(0)];
        while let Some(step) = steps.pop() {
            let b = match step {
                Step::Enter(b) => b,
                Step::Leave(mark) => {
                    for k in undo.drain(mark..) {
                        known.remove(&k);
                    }
                    continue;
                }
            };
            let mark = undo.len();
            let mut region = entry_region[b];
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            for i in body {
                map_operands(&mut self.insts[i as usize].op, |v| resolve(&repl, v));
                let class = self.class(&effects, i);
                if class == Effect::Reads
                    && let Some((f, args, _)) = self.raw_srv_load(i)
                {
                    let key = (region, f, args.to_vec());
                    if let Some(&first) = known.get(&key) {
                        repl[i as usize] = Some(first);
                        changed = true;
                        continue;
                    }
                    known.insert(key.clone(), V::Inst(i));
                    undo.push(key);
                } else if class == Effect::Writes {
                    region = n + i as usize;
                }
                kept.push(i);
            }
            self.blocks[b].body = kept;
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                self.blocks[b].term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
            steps.push(Step::Leave(mark));
            for &c in tree.children[b].iter().rev() {
                steps.push(Step::Enter(c));
            }
        }
        if !changed {
            return false;
        }
        for blk in &self.blocks {
            for &p in &blk.phis {
                map_operands(&mut self.insts[p as usize].op, |v| resolve(&repl, v));
            }
            for &i in &blk.body {
                map_operands(&mut self.insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    fn wave_rlf_arg(&self, v: V) -> Option<V> {
        let V::Inst(id) = v else { return None };
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return None;
        };
        if self.funcs[*f as usize]
            .name
            .starts_with("dx.op.waveReadLaneFirst.")
            && args.first().is_some_and(|&op| self.int_k(op) == Some((32, 118)))
        {
            args.get(1).copied()
        } else {
            None
        }
    }

    /// Checks that `rlf_v`, after replacing `dx.op.waveReadLaneFirst(118, arg)`
    /// calls inside `hdr` with `arg`, is structurally equal to loop-invariant `inv_v`.
    fn strip_rlf_eq(&self, in_hdr: &[bool], rlf_v: V, inv_v: V, depth: u8) -> bool {
        if depth > 16 {
            return false;
        }
        if let Some(arg) = self.wave_rlf_arg(rlf_v) {
            return self.strip_rlf_eq(in_hdr, arg, inv_v, depth + 1);
        }
        if let V::Inst(ri) = rlf_v
            && let Op::Select(_, t, f) = &self.insts[ri as usize].op
            && (self.wave_rlf_arg(*t) == Some(*f) || self.wave_rlf_arg(*f) == Some(*t))
        {
            let inner = if self.wave_rlf_arg(*t) == Some(*f) {
                *f
            } else {
                *t
            };
            return self.strip_rlf_eq(in_hdr, inner, inv_v, depth + 1);
        }
        if let (Some(ka), Some(kb)) = (self.int_k(rlf_v), self.int_k(inv_v)) {
            return ka == kb;
        }
        if let V::Inst(ri) = rlf_v
            && !in_hdr[ri as usize]
        {
            return rlf_v == inv_v;
        }
        let (V::Inst(ri), V::Inst(ii)) = (rlf_v, inv_v) else {
            return rlf_v == inv_v;
        };
        if in_hdr[ii as usize] {
            return false;
        }
        match (&self.insts[ri as usize].op, &self.insts[ii as usize].op) {
            (Op::Cast(ca, xa), Op::Cast(cb, xb)) => {
                ca == cb && self.strip_rlf_eq(in_hdr, *xa, *xb, depth + 1)
            }
            (Op::Extract(xa, ia), Op::Extract(xb, ib)) => {
                ia == ib && self.strip_rlf_eq(in_hdr, *xa, *xb, depth + 1)
            }
            (Op::Bin(oa, la, ra), Op::Bin(ob, lb, rb)) if oa == ob => {
                let direct = self.strip_rlf_eq(in_hdr, *la, *lb, depth + 1)
                    && self.strip_rlf_eq(in_hdr, *ra, *rb, depth + 1);
                if direct {
                    return true;
                }
                matches!(
                    oa,
                    Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor
                ) && self.strip_rlf_eq(in_hdr, *la, *rb, depth + 1)
                    && self.strip_rlf_eq(in_hdr, *ra, *lb, depth + 1)
            }
            (Op::Cmp(pa, la, ra), Op::Cmp(pb, lb, rb)) if pa == pb => {
                let direct = self.strip_rlf_eq(in_hdr, *la, *lb, depth + 1)
                    && self.strip_rlf_eq(in_hdr, *ra, *rb, depth + 1);
                if direct {
                    return true;
                }
                matches!(
                    *pa,
                    pred::EQ | pred::NE | pred::OEQ | pred::ONE | pred::UEQ | pred::UNE
                ) && self.strip_rlf_eq(in_hdr, *la, *rb, depth + 1)
                    && self.strip_rlf_eq(in_hdr, *ra, *lb, depth + 1)
            }
            (Op::Select(ca, ta, fa), Op::Select(cb, tb, fb)) => {
                self.strip_rlf_eq(in_hdr, *ca, *cb, depth + 1)
                    && self.strip_rlf_eq(in_hdr, *ta, *tb, depth + 1)
                    && self.strip_rlf_eq(in_hdr, *fa, *fb, depth + 1)
            }
            _ => false,
        }
    }

    fn flatten_bool_and(&self, v: V, out: &mut Vec<V>, depth: u8) {
        if depth < 16
            && let V::Inst(id) = v
            && let Op::Bin(Bin::And, a, b) = self.insts[id as usize].op
        {
            self.flatten_bool_and(a, out, depth + 1);
            self.flatten_bool_and(b, out, depth + 1);
            return;
        }
        out.push(v);
    }

    fn collect_negated_conjuncts(&self, v: V, out: &mut Vec<V>, depth: u8) -> bool {
        if depth > 16 {
            return false;
        }
        let V::Inst(id) = v else { return false };
        match self.insts[id as usize].op {
            Op::Bin(Bin::Xor, a, b) => {
                if self.int_k(b) == Some((1, 1)) {
                    self.flatten_bool_and(a, out, 0);
                    true
                } else if self.int_k(a) == Some((1, 1)) {
                    self.flatten_bool_and(b, out, 0);
                    true
                } else {
                    false
                }
            }
            Op::Select(cond, t, f) if self.int_k(f) == Some((1, 1)) => {
                self.flatten_bool_and(cond, out, 0);
                self.collect_negated_conjuncts(t, out, depth + 1)
            }
            Op::Select(cond, t, f) if self.int_k(t) == Some((1, 1)) => {
                let V::Inst(cid) = cond else { return false };
                let Op::Bin(Bin::Xor, a, b) = self.insts[cid as usize].op else {
                    return false;
                };
                if self.int_k(b) == Some((1, 1)) {
                    self.flatten_bool_and(a, out, 0);
                } else if self.int_k(a) == Some((1, 1)) {
                    self.flatten_bool_and(b, out, 0);
                } else {
                    return false;
                }
                self.collect_negated_conjuncts(f, out, depth + 1)
            }
            Op::Bin(Bin::Or, a, b) => {
                self.collect_negated_conjuncts(a, out, depth + 1)
                    && self.collect_negated_conjuncts(b, out, depth + 1)
            }
            _ => false,
        }
    }

    /// [`FOLD`]: collapses single-block `dx.op.waveReadLaneFirst` waterfall
    /// self-loops whose match payload is loop-invariant (pure ALU / reads) and
    /// whose match condition compares `waveReadLaneFirst`-scalarized tuple words
    /// against the lane's own pre-loop tuple over `>= 64` iterations.
    pub(super) fn collapse_invariant_wave_waterfalls(&mut self) -> bool {
        let n_blocks = self.blocks.len();
        if n_blocks < 3 {
            return false;
        }
        let effects = self.effects();
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &s in successors(blk.term).iter() {
                preds[s].push(b);
            }
        }
        let mut uses = vec![0u32; self.insts.len()];
        for blk in &self.blocks {
            for &id in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v {
                        uses[u as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), _, _)) = blk.term {
                uses[c as usize] += 1;
            }
        }

        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut any = false;

        for hdr in 1..n_blocks {
            if preds[hdr].len() != 2 {
                continue;
            }
            let pre = if preds[hdr][0] == hdr && preds[hdr][1] != hdr {
                preds[hdr][1]
            } else if preds[hdr][1] == hdr && preds[hdr][0] != hdr {
                preds[hdr][0]
            } else {
                continue;
            };
            if !matches!(self.blocks[pre].term, Some(Term::Br(t)) if t == hdr) {
                continue;
            }
            let Some(Term::CondBr(cond_v, t_blk, f_blk)) = self.blocks[hdr].term else {
                continue;
            };
            let (cont_on_true, exit_b) = if t_blk == hdr && f_blk != hdr {
                (true, f_blk)
            } else if f_blk == hdr && t_blk != hdr {
                (false, t_blk)
            } else {
                continue;
            };
            if self.blocks[hdr].phis.is_empty() {
                continue;
            }

            // Ensure no writes or unsupported wave/quad ops inside `hdr`.
            let effects_ok = self.blocks[hdr].body.iter().all(|&id| {
                match self.class(&effects, id) {
                    Effect::Pure | Effect::Reads => true,
                    Effect::Lanes => self.wave_rlf_arg(V::Inst(id)).is_some(),
                    Effect::Writes => false,
                }
            });
            if !effects_ok {
                continue;
            }

            let mut in_hdr = vec![false; self.insts.len()];
            for &id in self.blocks[hdr]
                .phis
                .iter()
                .chain(&self.blocks[hdr].body)
            {
                in_hdr[id as usize] = true;
            }

            // Identify counter PHI (`i_phi = phi(0, i_phi + 1)`) and accumulator PHIs
            // (`acc = phi(init, select(match_cond, val_m, acc))`).
            let two_arm = |phi_id: u32| -> Option<(V, V)> {
                let Op::Phi(inc) = &self.insts[phi_id as usize].op else {
                    return None;
                };
                if inc.len() != 2 {
                    return None;
                }
                if inc[0].1 == pre && inc[1].1 == hdr {
                    Some((inc[0].0, inc[1].0))
                } else if inc[1].1 == pre && inc[0].1 == hdr {
                    Some((inc[1].0, inc[0].0))
                } else {
                    None
                }
            };

            let mut counter: Option<(u32, u32, u32)> = None;
            let mut acc_phis: Vec<(u32, u32)> = Vec::new();
            let mut match_cond: Option<V> = None;
            let mut phis_ok = true;
            for &phi_id in &self.blocks[hdr].phis {
                let Some((pre_v, back_v)) = two_arm(phi_id) else {
                    phis_ok = false;
                    break;
                };
                if let Some((w, 0)) = self.int_k(pre_v)
                    && let V::Inst(next_id) = back_v
                    && in_hdr[next_id as usize]
                    && let Op::Bin(Bin::Add, a, b) = self.insts[next_id as usize].op
                    && ((a == V::Inst(phi_id) && self.int_k(b) == Some((w, 1)))
                        || (b == V::Inst(phi_id) && self.int_k(a) == Some((w, 1))))
                {
                    if counter.is_some() {
                        phis_ok = false;
                        break;
                    }
                    counter = Some((phi_id, w, next_id));
                    continue;
                }
                let V::Inst(upd_id) = back_v else {
                    phis_ok = false;
                    break;
                };
                let Op::Select(sel_c, _, sel_f) = self.insts[upd_id as usize].op else {
                    phis_ok = false;
                    break;
                };
                if !in_hdr[upd_id as usize] || sel_f != V::Inst(phi_id) {
                    phis_ok = false;
                    break;
                }
                match match_cond {
                    None => match_cond = Some(sel_c),
                    Some(prev_c) if prev_c == sel_c => {}
                    Some(_) => {
                        phis_ok = false;
                        break;
                    }
                }
                acc_phis.push((phi_id, upd_id));
            }
            if !phis_ok {
                continue;
            }
            let Some((i_phi, cnt_w, i_next)) = counter else {
                continue;
            };
            if acc_phis.is_empty() != match_cond.is_none() {
                continue;
            }

            // Check either `cond_v == And(no_match, i_next < K)` (when looping on true)
            // or `cond_v == Or(match_cond, i_next >= K)` (when exiting on true), with `K >= 64`.
            let V::Inst(cond_id) = cond_v else {
                continue;
            };
            let is_bound = |v: V| -> bool {
                let V::Inst(id) = v else { return false };
                let Op::Cmp(p, x, y) = self.insts[id as usize].op else {
                    return false;
                };
                let next_v = V::Inst(i_next);
                if cont_on_true {
                    match (p, x == next_v, y == next_v) {
                        (pred::IULT, true, false) => {
                            self.int_k(y).is_some_and(|(w, k)| w == cnt_w && k >= 64)
                        }
                        (pred::IULE, true, false) => {
                            self.int_k(y).is_some_and(|(w, k)| w == cnt_w && k >= 63)
                        }
                        (pred::IUGT, false, true) => {
                            self.int_k(x).is_some_and(|(w, k)| w == cnt_w && k >= 64)
                        }
                        (pred::IUGE, false, true) => {
                            self.int_k(x).is_some_and(|(w, k)| w == cnt_w && k >= 63)
                        }
                        _ => false,
                    }
                } else {
                    match (p, x == next_v, y == next_v) {
                        (pred::IUGE, true, false) => {
                            self.int_k(y).is_some_and(|(w, k)| w == cnt_w && k >= 64)
                        }
                        (pred::IUGT, true, false) => {
                            self.int_k(y).is_some_and(|(w, k)| w == cnt_w && k >= 63)
                        }
                        (pred::IULE, false, true) => {
                            self.int_k(x).is_some_and(|(w, k)| w == cnt_w && k >= 64)
                        }
                        (pred::IULT, false, true) => {
                            self.int_k(x).is_some_and(|(w, k)| w == cnt_w && k >= 63)
                        }
                        _ => false,
                    }
                }
            };
            let mut conjs = Vec::new();
            let mut branch_ok = false;
            match self.insts[cond_id as usize].op {
                Op::Bin(Bin::And, ca, cb) if cont_on_true => {
                    let no_match = if is_bound(cb) {
                        Some(ca)
                    } else if is_bound(ca) {
                        Some(cb)
                    } else {
                        None
                    };
                    if let (Some(no_match), Some(mc)) = (no_match, match_cond) {
                        self.flatten_bool_and(mc, &mut conjs, 0);
                        let mut neg_conjs = Vec::new();
                        if self.collect_negated_conjuncts(no_match, &mut neg_conjs, 0)
                            && conjs.len() == neg_conjs.len()
                            && conjs.iter().all(|c| neg_conjs.contains(c))
                            && neg_conjs.iter().all(|c| conjs.contains(c))
                        {
                            branch_ok = true;
                        }
                    }
                }
                Op::Bin(Bin::Or, ca, cb) if !cont_on_true => {
                    let pos_match = if is_bound(cb) {
                        Some(ca)
                    } else if is_bound(ca) {
                        Some(cb)
                    } else {
                        None
                    };
                    if let Some(pm) = pos_match {
                        self.flatten_bool_and(pm, &mut conjs, 0);
                        if let Some(mc) = match_cond {
                            let mut mc_conjs = Vec::new();
                            self.flatten_bool_and(mc, &mut mc_conjs, 0);
                            branch_ok = conjs.len() == mc_conjs.len()
                                && conjs.iter().all(|c| mc_conjs.contains(c))
                                && mc_conjs.iter().all(|c| conjs.contains(c));
                        } else {
                            branch_ok = !conjs.is_empty();
                        }
                    }
                }
                _ => {}
            }
            if !branch_ok {
                continue;
            }

            // Every conjunct in `match_cond` must compare a `waveReadLaneFirst`
            // expression against the matching pre-loop expression, ensuring the
            // first active lane matches on every iteration and every active
            // lane exits within <= 64 <= K iterations.
            let conjuncts_ok = conjs.iter().all(|&c| {
                let V::Inst(cid) = c else { return false };
                let Op::Cmp(pred::EQ, lhs, rhs) = self.insts[cid as usize].op else {
                    return false;
                };
                let inv_lhs = !matches!(lhs, V::Inst(i) if in_hdr[i as usize]);
                let inv_rhs = !matches!(rhs, V::Inst(i) if in_hdr[i as usize]);
                (inv_rhs && self.strip_rlf_eq(&in_hdr, lhs, rhs, 0))
                    || (inv_lhs && self.strip_rlf_eq(&in_hdr, rhs, lhs, 0))
            });
            if !conjuncts_ok {
                continue;
            }

            // Counter and accumulator PHIs must stay internal to `hdr`:
            // `i_phi` used only by `i_next`, `acc_m` used only by `upd_m`.
            if uses[i_phi as usize] != 1 || acc_phis.iter().any(|&(acc, _)| uses[acc as usize] != 1)
            {
                continue;
            }

            // Collect all instructions inside `hdr` that may be observed outside
            // `hdr`: all `val_m`s of accumulator selects plus any `hdr.body`
            // instruction other than `upd_m`s used outside `hdr`.
            let mut is_upd = vec![false; self.insts.len()];
            let mut roots = Vec::new();
            for &(_, upd_id) in &acc_phis {
                is_upd[upd_id as usize] = true;
                let Op::Select(_, val_m, _) = self.insts[upd_id as usize].op else {
                    unreachable!();
                };
                roots.push(val_m);
            }
            let mut ext_uses = vec![0u32; self.insts.len()];
            for &id in self.blocks[hdr]
                .phis
                .iter()
                .chain(&self.blocks[hdr].body)
            {
                ext_uses[id as usize] = uses[id as usize];
            }
            for &id in self.blocks[hdr]
                .phis
                .iter()
                .chain(&self.blocks[hdr].body)
            {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v
                        && in_hdr[u as usize]
                    {
                        ext_uses[u as usize] -= 1;
                    }
                });
            }
            if let Term::CondBr(V::Inst(c), _, _) = self.blocks[hdr].term.unwrap()
                && in_hdr[c as usize]
            {
                ext_uses[c as usize] -= 1;
            }
            if ext_uses[i_phi as usize] != 0
                || ext_uses[i_next as usize] != 0
                || acc_phis
                    .iter()
                    .any(|&(acc, _)| ext_uses[acc as usize] != 0)
            {
                continue;
            }
            for &id in &self.blocks[hdr].body {
                if !is_upd[id as usize] && ext_uses[id as usize] > 0 {
                    roots.push(V::Inst(id));
                }
            }

            // ReVIctory 0a66c9578a safety guard (using sound #1635 wave_uniform):
            // compute wave-uniformity so a `createHandleFromHeap(..., nonUniform=0)`
            // whose index is NOT provably wave-uniform in `pre` is NEVER hoisted out
            // of a waterfall loop into `pre` where lanes are divergent!
            let uni = self.wave_uniform();
            let mut hoist_mark = vec![false; self.insts.len()];
            let mut stack = roots;
            let mut payload_ok = true;
            while let Some(v) = stack.pop() {
                let V::Inst(id) = v else { continue };
                if !in_hdr[id as usize] || hoist_mark[id as usize] {
                    continue;
                }
                let divergent_uniform_handle = matches!(
                    &self.insts[id as usize].op,
                    Op::Call(f, args)
                        if (self.funcs[*f as usize].name == "dx.op.createHandleFromHeap"
                            && args.get(3).is_some_and(|&nu| self.int_k(nu) == Some((1, 0)))
                            && !args.get(1).is_some_and(|&idx| uni.is_u(idx, pre)))
                        || (self.funcs[*f as usize].name == "dx.op.createHandleFromBinding"
                            && args.get(3).is_some_and(|&nu| self.int_k(nu) == Some((1, 0)))
                            && !args.get(2).is_none_or(|&idx| uni.is_u(idx, pre)))
                );
                if matches!(self.insts[id as usize].op, Op::Phi(..))
                    || is_upd[id as usize]
                    || matches!(
                        self.class(&effects, id),
                        Effect::Lanes | Effect::Writes
                    )
                    || divergent_uniform_handle
                {
                    payload_ok = false;
                    break;
                }
                hoist_mark[id as usize] = true;
                for_each_operand(&self.insts[id as usize].op, |op| stack.push(op));
            }
            if !payload_ok {
                continue;
            }

            // Hoist payload instructions into `pre` in dependency order.
            let hoisted: Vec<u32> = self.blocks[hdr]
                .body
                .iter()
                .copied()
                .filter(|&id| hoist_mark[id as usize])
                .collect();
            self.blocks[pre].body.extend(hoisted);
            for &(_, upd_id) in &acc_phis {
                let Op::Select(_, val_m, _) = self.insts[upd_id as usize].op else {
                    unreachable!();
                };
                repl[upd_id as usize] = Some(val_m);
            }

            self.blocks[pre].term = Some(Term::Br(exit_b));
            for &phi_id in &self.blocks[exit_b].phis {
                if let Op::Phi(inc) = &mut self.insts[phi_id as usize].op {
                    for (_, b) in inc.iter_mut() {
                        if *b == hdr {
                            *b = pre;
                        }
                    }
                }
            }
            self.blocks[hdr].phis.clear();
            self.blocks[hdr].body.clear();
            self.blocks[hdr].term = Some(Term::Ret);
            preds[hdr].clear();
            preds[exit_b].retain(|&p| p != hdr);
            preds[exit_b].push(pre);
            any = true;
        }

        if !any {
            return false;
        }
        for inst in &mut self.insts {
            map_operands(&mut inst.op, |v| resolve(&repl, v));
        }
        for blk in &mut self.blocks {
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        true
    }
}

#[cfg(test)]
mod dom_waterfall_tests {
    use super::*;

    fn count_calls(m: &Module, name: &str) -> usize {
        m.blocks
            .iter()
            .flat_map(|b| &b.body)
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Call(f, _) if m.funcs[f as usize].name == name))
            .count()
    }

    #[test]
    fn redundant_barriers_collapse_unless_separated_by_memory_ops() {
        let mut m = Module::default();
        let void_ty = m.void();
        let i32t = m.int(32);
        let bar_ty = m.func_ty(void_ty, vec![i32t, i32t]);
        let bar = m.function("dx.op.barrier", bar_ty, Some(Attr::NoUnwind), false);
        let wr_ty = m.func_ty(void_ty, vec![i32t]);
        let wr = m.function("test.write", wr_ty, Some(Attr::NoUnwind), false);
        let b = m.new_block();
        let k80 = m.i32(80);
        let k1 = m.i32(1);
        let k9 = m.i32(9);
        // Back-to-back barriers where 9 covers 1 -> collapse to 1 barrier (9)
        m.call(b, bar, vec![k80, k1]);
        m.call(b, bar, vec![k80, k9]);
        // Memory write between barriers -> next barrier must stay
        m.call(b, wr, vec![k1]);
        m.call(b, bar, vec![k80, k1]);
        m.terminate(b, Term::Ret);
        crate::emit::with_dom_loads_waterfall(true, || m.optimise(ALL));
        assert_eq!(count_calls(&m, "dx.op.barrier"), 2);
    }

    #[test]
    fn raw_srv_reuse_requires_dominance_and_an_unbroken_memory_region() {
        let build = || {
            let mut m = Module::default();
            let void_ty = m.void();
            let i1t = m.int(1);
            let i8t = m.int(8);
            let i32t = m.int(32);
            let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let (k0, k4, k11, k139, k140, k216, k218) = (
                m.i32(0),
                m.i32(4),
                m.i32(11),
                m.i32(139),
                m.i32(140),
                m.i32(216),
                m.i32(218),
            );
            let mask1 = m.i8(1);
            let props = m.aggregate(props_ty, &[k11, k0]);
            let bfalse = m.bool(false);
            let heap_ty = m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
            let heap_fn = m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
            let ann_ty = m.func_ty(i32t, vec![i32t, i32t, props_ty]);
            let ann_fn = m.function("dx.op.annotateHandle", ann_ty, Some(Attr::ReadNone), false);
            let load_ty = m.func_ty(i32t, vec![i32t, i32t, i32t, i32t, i8t, i32t]);
            let raw_load = m.function("dx.op.rawBufferLoad.i32", load_ty, Some(Attr::ReadOnly), false);
            let store_ty = m.func_ty(void_ty, vec![i32t, i32t, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t]);
            let raw_store = m.function("dx.op.rawBufferStore.i32", store_ty, Some(Attr::NoUnwind), false);
            let load_in_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
            let load_in = m.function("dx.op.loadInput.i32", load_in_ty, Some(Attr::ReadNone), false);

            let b0 = m.new_block();
            let b1 = m.new_block();
            let b2 = m.new_block();
            let b3 = m.new_block();
            let dyn_v = m.call(b0, load_in, vec![k4, k0, k0]);
            let cond = m.cmp(b0, pred::NE, dyn_v, k0);
            let h = m.call(b0, heap_fn, vec![k218, k0, bfalse, bfalse]);
            let ah = m.call(b0, ann_fn, vec![k216, h, props]);
            let r0 = m.call(b0, raw_load, vec![k139, ah, k0, k0, mask1, k4]);
            m.terminate(b0, Term::CondBr(cond, b1, b2));
            // b1 does NOT write memory -> r1 reuses r0 when W9-PR3145-SEL is enabled
            let r1 = m.call(b1, raw_load, vec![k139, ah, k0, k0, mask1, k4]);
            m.terminate(b1, Term::Br(b3));
            // b2 writes a buffer -> disables FIXED and starts a new memory region;
            // neither r2 nor join b3 may reuse r0.
            m.call(b2, raw_store, vec![k140, ah, k0, k0, r0, k0, k0, k0, mask1, k4]);
            let r2 = m.call(b2, raw_load, vec![k139, ah, k0, k0, mask1, k4]);
            m.terminate(b2, Term::Br(b3));
            let p = m.phi(b3, i32t);
            m.set_phi(p, vec![(r1, b1), (r2, b2)]);
            let r3 = m.call(b3, raw_load, vec![k139, ah, k0, k0, mask1, k4]);
            let sum = m.bin(b3, Bin::Add, p, r3);
            m.call(b3, raw_store, vec![k140, ah, k4, k0, sum, k0, k0, k0, mask1, k4]);
            m.terminate(b3, Term::Ret);
            m
        };

        let mut off = build();
        crate::emit::with_dom_loads_waterfall(false, || off.optimise(ALL));
        assert_eq!(count_calls(&off, "dx.op.rawBufferLoad.i32"), 4, "Bank 0 default OFF keeps all 4 loads");

        let mut on = build();
        crate::emit::with_dom_loads_waterfall(true, || on.optimise(ALL));
        // r0 (b0), r2 (b2 after write), r3 (b3 after join with write) stay; r1 (b1) eliminated!
        assert_eq!(count_calls(&on, "dx.op.rawBufferLoad.i32"), 3, "Bank 1 W9-PR3145-SEL eliminates dominated r1 only");
    }

    /// ReVIctory 0a66c9578a regression guard: a waterfall loop whose payload
    /// creates a `nonUniform=0` heap handle on a divergent lane index MUST NOT
    /// collapse (collapsing would hoist the uniform handle into `pre` where
    /// lanes are divergent!).
    #[test]
    fn waterfall_with_divergent_uniform_heap_handle_does_not_collapse() {
        let mut m = Module::default();
        let void_ty = m.void();
        let i1t = m.int(1);
        let i32t = m.int(32);
        let (k0, k1, k4, k118, k218, k256) = (
            m.i32(0),
            m.i32(1),
            m.i32(4),
            m.i32(118),
            m.i32(218),
            m.i32(256),
        );
        let bfalse = m.bool(false);

        let load_in_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        let load_in = m.function("dx.op.loadInput.i32", load_in_ty, Some(Attr::ReadNone), false);
        let rlf_ty = m.func_ty(i32t, vec![i32t, i32t]);
        let rlf_fn = m.function("dx.op.waveReadLaneFirst.i32", rlf_ty, Some(Attr::NoUnwind), false);
        let heap_ty = m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
        let heap_fn = m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
        let wr_ty = m.func_ty(void_ty, vec![i32t, i32t]);
        let writes = m.function("test.write", wr_ty, Some(Attr::NoUnwind), false);

        let pre = m.new_block();
        let hdr = m.new_block();
        let exit = m.new_block();
        let lane_idx = m.call(pre, load_in, vec![k4, k0, k0]);
        m.terminate(pre, Term::Br(hdr));

        let i_phi = m.phi(hdr, i32t);
        let acc_phi = m.phi(hdr, i32t);
        let rlf = m.call(hdr, rlf_fn, vec![k118, lane_idx]);
        let matched = m.cmp(hdr, pred::EQ, rlf, lane_idx);
        let h = m.call(hdr, heap_fn, vec![k218, lane_idx, bfalse, bfalse]);
        let upd = m.select(hdr, matched, h, acc_phi);
        let i_next = m.bin(hdr, Bin::Add, i_phi, k1);
        let bound = m.cmp(hdr, pred::IUGE, i_next, k256);
        let exit_cond = m.bin(hdr, Bin::Or, matched, bound);
        m.set_phi(i_phi, vec![(k0, pre), (i_next, hdr)]);
        m.set_phi(acc_phi, vec![(k0, pre), (upd, hdr)]);
        m.terminate(hdr, Term::CondBr(exit_cond, exit, hdr));

        m.call(exit, writes, vec![upd, k0]);
        m.terminate(exit, Term::Ret);

        crate::emit::with_dom_loads_waterfall(true, || m.optimise(ALL));
        assert!(
            m.reached()[hdr],
            "waterfall loop creating a non-uniform-indexed uniform heap handle must NOT collapse"
        );
    }

    #[test]
    fn invariant_wave_waterfall_loop_collapses_when_payload_is_safe() {
        let mut m = Module::default();
        let void_ty = m.void();
        let i32t = m.int(32);
        let (k0, k1, k4, k118, k256) = (m.i32(0), m.i32(1), m.i32(4), m.i32(118), m.i32(256));
        let load_in_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        let load_in = m.function("dx.op.loadInput.i32", load_in_ty, Some(Attr::ReadNone), false);
        let rlf_ty = m.func_ty(i32t, vec![i32t, i32t]);
        let rlf_fn = m.function("dx.op.waveReadLaneFirst.i32", rlf_ty, Some(Attr::NoUnwind), false);
        let wr_ty = m.func_ty(void_ty, vec![i32t, i32t]);
        let writes = m.function("test.write", wr_ty, Some(Attr::NoUnwind), false);

        let pre = m.new_block();
        let hdr = m.new_block();
        let exit = m.new_block();
        let lane_idx = m.call(pre, load_in, vec![k4, k0, k0]);
        m.terminate(pre, Term::Br(hdr));

        let i_phi = m.phi(hdr, i32t);
        let acc_phi = m.phi(hdr, i32t);
        let rlf = m.call(hdr, rlf_fn, vec![k118, lane_idx]);
        let matched = m.cmp(hdr, pred::EQ, rlf, lane_idx);
        let payload = m.bin(hdr, Bin::Add, lane_idx, k4);
        let upd = m.select(hdr, matched, payload, acc_phi);
        let i_next = m.bin(hdr, Bin::Add, i_phi, k1);
        let bound = m.cmp(hdr, pred::IUGE, i_next, k256);
        let exit_cond = m.bin(hdr, Bin::Or, matched, bound);
        m.set_phi(i_phi, vec![(k0, pre), (i_next, hdr)]);
        m.set_phi(acc_phi, vec![(k0, pre), (upd, hdr)]);
        m.terminate(hdr, Term::CondBr(exit_cond, exit, hdr));

        m.call(exit, writes, vec![upd, k0]);
        m.terminate(exit, Term::Ret);

        crate::emit::with_dom_loads_waterfall(true, || m.optimise(ALL));
        assert!(
            !m.reached()[hdr],
            "invariant wave waterfall loop with pure payload should collapse"
        );
    }
}
