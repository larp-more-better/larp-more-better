//! Upstream #1635: sound wave-uniformity analysis (`fold_uniform_wave_reads`
//! and clearing `nonUniformIndex` on uniform heap handles), gated behind
//! `W9-PR1635` (default OFF in Bank 0, Bank-1 second-bank PSO toggleable).

use super::*;

impl Module {
    /// `x` where `v` is the first lane's read of `x`.
    fn first_lane_of(&self, v: V) -> Option<V> {
        let V::Inst(i) = v else { return None };
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        match &args[..] {
            &[op, x]
                if self.funcs[*f as usize]
                    .name
                    .starts_with("dx.op.waveReadLaneFirst.")
                    && self.int_k(op) == Some((32, 118)) =>
            {
                Some(x)
            }
            _ => None,
        }
    }

    /// Whether `h` is a handle annotated as a raw buffer the program cannot
    /// write through it (kind 11, without the UAV bit).
    fn read_only_raw(&self, h: Option<V>) -> bool {
        let Some(V::Inst(h)) = h else { return false };
        let Op::Call(f, args) = &self.insts[h as usize].op else {
            return false;
        };
        let Some(&V::Const(props)) = args.get(2) else {
            return false;
        };
        let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
            return false;
        };
        self.funcs[*f as usize].name == "dx.op.annotateHandle"
            && fields
                .first()
                .is_some_and(|&k| self.int_k(V::Const(k)) == Some((32, 11)))
    }

    /// [`FOLD`]: which values are one value in every lane of the host wave
    /// that has them: constants, the group's id, the results of wave
    /// operations, reads of constant buffers and of read-only raw buffers at
    /// such places, arithmetic of such values, and a join of such values
    /// where every lane comes by the same edge (no branch of a lane's own
    /// condition parts the lanes between the block above the join and the
    /// edge, or one that does lets them meet again before it). A value made
    /// in a loop that such a branch parts is not one outside that loop:
    /// its lanes may leave in different rounds.
    pub(super) fn wave_uniform(&self) -> Uniform<'_> {
        let n = self.blocks.len();
        let tree = self.dominator_tree();
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        for &b in &tree.order {
            for &c in &tree.children[b] {
                idom[c] = b;
            }
        }
        let mut block_of = vec![usize::MAX; self.insts.len()];
        for &b in &tree.order {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                block_of[i as usize] = b;
            }
        }
        let uni = block_of.iter().map(|&b| b != usize::MAX).collect();
        let mut u = Uniform {
            m: self,
            block_of,
            preds: tree.preds,
            idom,
            loops: Vec::new(),
            parted: Vec::new(),
            uni,
        };
        for &h in &tree.order {
            let latches: Vec<usize> = u.preds[h]
                .iter()
                .copied()
                .filter(|&p| u.dominates(h, p))
                .collect();
            if latches.is_empty() {
                continue;
            }
            let mut body = vec![false; n];
            body[h] = true;
            let mut stack = latches;
            while let Some(x) = stack.pop() {
                if !body[x] {
                    body[x] = true;
                    stack.extend(&u.preds[x]);
                }
            }
            u.loops.push(body);
        }
        u.parted = vec![false; u.loops.len()];
        // From every value one value, until each holds of its operands.
        loop {
            let mut changed = false;
            for i in 0..self.insts.len() {
                if u.uni[i] && !u.op(i as u32) {
                    u.uni[i] = false;
                    changed = true;
                }
            }
            for l in 0..u.loops.len() {
                if !u.parted[l] && (0..n).any(|x| u.loops[l][x] && u.lane_branch(x).is_some()) {
                    u.parted[l] = true;
                    changed = true;
                }
            }
            if !changed {
                return u;
            }
        }
    }

    /// [`FOLD`]: see [`Module::wave_uniform`]. Returns whether anything
    /// changed.
    pub(super) fn fold_uniform_wave_reads(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let (repl, heap) = {
            let u = self.wave_uniform();
            let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
            let mut heap = Vec::new();
            for (i, &b) in u.block_of.iter().enumerate() {
                let Op::Call(f, args) = &self.insts[i].op else {
                    continue;
                };
                if b == usize::MAX {
                    continue;
                }
                if let Some(x) = self.first_lane_of(V::Inst(i as u32))
                    && u.is_u(x, b)
                {
                    repl[i] = Some(x);
                } else if self.funcs[*f as usize].name == "dx.op.createHandleFromHeap"
                    && let &[_, index, _, per_lane] = &args[..]
                    && self.int_k(per_lane) == Some((1, 1))
                    && u.is_u(index, b)
                {
                    heap.push(i);
                }
            }
            (repl, heap)
        };
        let no = self.bool(false);
        for &i in &heap {
            if let Op::Call(_, args) = &mut self.insts[i].op {
                args[3] = no;
            }
        }
        if repl.iter().all(Option::is_none) {
            return !heap.is_empty();
        }
        let (blocks, insts) = (&mut self.blocks, &mut self.insts);
        for blk in blocks.iter_mut() {
            blk.body.retain(|&i| repl[i as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        for blk in blocks.iter() {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

}

/// [`FOLD`]: which values are one value in every lane of the host wave that
/// has them, where a wave operation reads them (see [`Module::wave_uniform`]).
pub(super) struct Uniform<'a> {
    m: &'a Module,
    /// Per instruction: its block (`usize::MAX`: in none reached).
    block_of: Vec<usize>,
    preds: Vec<Vec<usize>>,
    idom: Vec<usize>,
    /// Per loop: its blocks.
    loops: Vec<Vec<bool>>,
    /// Per loop: whether a lane's branch in it parts its lanes (they may
    /// then leave it in different rounds).
    parted: Vec<bool>,
    /// Per instruction: whether its result is one value.
    uni: Vec<bool>,
}

impl Uniform<'_> {
    fn dominates(&self, a: usize, mut b: usize) -> bool {
        loop {
            if a == b {
                return true;
            }
            if b == 0 || self.idom[b] == usize::MAX {
                return false;
            }
            b = self.idom[b];
        }
    }

    /// Whether `v` is one value in the lanes that read it in block `at`: and
    /// was not made in a loop whose lanes may leave it in different rounds,
    /// outside that loop.
    pub(super) fn is_u(&self, v: V, at: usize) -> bool {
        let V::Inst(i) = v else { return true };
        let b = self.block_of[i as usize];
        self.uni[i as usize]
            && !(self.loops.iter().zip(&self.parted)).any(|(l, &p)| p && l[b] && !l[at])
    }

    /// The two sides of block `x`'s branch, if it parts the lanes.
    fn lane_branch(&self, x: usize) -> Option<(usize, usize)> {
        match self.m.blocks[x].term {
            Some(Term::CondBr(c, t, f)) if t != f && !self.is_u(c, x) => Some((t, f)),
            _ => None,
        }
    }

    /// Whether instruction `i` gives one value, its operands as [`Self::uni`]
    /// says.
    fn op(&self, i: u32) -> bool {
        let at = self.block_of[i as usize];
        let u = |v: V| self.is_u(v, at);
        match &self.m.insts[i as usize].op {
            Op::Bin(_, a, b) | Op::Cmp(_, a, b) => u(*a) && u(*b),
            Op::Cast(_, v) | Op::Extract(v, _) => u(*v),
            // Either side where they are one value: the first lane's read of
            // the other (a helper lane taking its own, `helper_reads_own`).
            Op::Select(c, t, f) => {
                u(*t)
                    && u(*f)
                    && (u(*c)
                        || self.m.first_lane_of(*t) == Some(*f)
                        || self.m.first_lane_of(*f) == Some(*t))
            }
            Op::Phi(incoming) => self.join(at, incoming),
            Op::Call(f, args) => {
                let name = self.m.funcs[*f as usize].name.as_str();
                let name = name.strip_prefix("dx.op.").unwrap_or(name);
                let arg = |n: usize| args.get(n).is_some_and(|&a| u(a));
                if [
                    "groupId.",
                    "waveReadLaneFirst.",
                    "waveActiveAllEqual.",
                    "waveActiveOp.",
                    "waveActiveBit.",
                ]
                .iter()
                .any(|p| name.starts_with(p))
                    || matches!(
                        name,
                        "waveAnyTrue" | "waveAllTrue" | "waveActiveBallot"
                    )
                {
                    true
                } else if name == "createHandleFromBinding" {
                    // Its binding and its index in that binding's range,
                    // which a lane may choose for itself.
                    arg(1) && arg(2)
                } else if name.starts_with("cbufferLoadLegacy.") {
                    arg(1) && arg(2)
                } else if name == "createHandleFromHeap" || name == "annotateHandle" {
                    arg(1)
                } else if name.starts_with("waveReadLaneAt.") {
                    arg(2)
                } else if name.starts_with("rawBufferLoad.") {
                    // Of a raw buffer read-only through this view; the
                    // second offset is unused.
                    self.m.read_only_raw(args.get(1).copied()) && arg(1) && arg(2)
                } else if [
                    "unary.",
                    "unaryBits.",
                    "binary.",
                    "tertiary.",
                    "isSpecialFloat.",
                    "dot",
                ]
                .iter()
                .any(|p| name.starts_with(p))
                {
                    args.iter().all(|&a| u(a))
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// Whether a join in block `b` of `incoming` gives one value: each of
    /// them at the end of its block, and every lane at the join came by
    /// the same edge (no lane's branch since the block above `b`, or since
    /// a loop's start for the edge that goes round it, parts the lanes
    /// before they meet again short of the edge).
    fn join(&self, b: usize, incoming: &[(V, usize)]) -> bool {
        if b == 0
            || !incoming
                .iter()
                .all(|&(v, p)| self.idom[p] != usize::MAX && self.is_u(v, p))
        {
            return false;
        }
        let n = self.m.blocks.len();
        let mut seen = vec![false; n];
        let mut leaves = vec![false; n];
        let mut region = Vec::new();
        for &(_, pred) in incoming {
            let stop = if self.dominates(b, pred) {
                b
            } else {
                self.idom[b]
            };
            for &x in &region {
                seen[x] = false;
                leaves[x] = false;
            }
            // The blocks from `stop` to `pred`.
            region.clear();
            region.push(pred);
            seen[pred] = true;
            let mut stack = vec![pred];
            while let Some(x) = stack.pop() {
                if x == stop {
                    continue;
                }
                if x == 0 {
                    return false;
                }
                for &p in &self.preds[x] {
                    if !seen[p] {
                        seen[p] = true;
                        region.push(p);
                        stack.push(p);
                    }
                }
            }
            // Those with a way out of them other than by `pred` (to the
            // loop's start, round a loop).
            let mut more = true;
            while more {
                more = false;
                for &x in &region {
                    if x == pred || x == stop || leaves[x] {
                        continue;
                    }
                    let out = successors(self.m.blocks[x].term).iter().any(|&s| {
                        !seen[s]
                            || (stop == b && s == stop)
                            || (s != pred && s != stop && leaves[s])
                    });
                    if out {
                        leaves[x] = true;
                        more = true;
                    }
                }
            }
            for &x in &region {
                let Some((t, f)) = self.lane_branch(x) else {
                    continue;
                };
                if x == pred
                    || x == stop
                    || !seen[t]
                    || !seen[f]
                    || (stop == b && (t == stop || f == stop))
                    || leaves[t]
                    || leaves[f]
                {
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod wave_tests {
    use super::*;

    /// `main`'s entry block and the declarations the tests call.
    struct Kit {
        m: Module,
        b: usize,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit { m, b }
    }

    impl Kit {
        /// `dx.op.<name>` of `opcode` and `args`, in block `b`.
        fn op(&mut self, b: usize, name: &str, attr: Attr, ret: Ty, code: u32, args: &[V]) -> V {
            let i32t = self.m.int(32);
            let mut params = vec![i32t];
            params.extend(args.iter().map(|&a| self.m.type_of(a)));
            let fty = self.m.func_ty(ret, params);
            self.m.ptr(fty);
            let f = self
                .m
                .function(&format!("dx.op.{name}"), fty, Some(attr), false);
            let mut call = vec![self.m.i32(code)];
            call.extend_from_slice(args);
            self.m.call(b, f, call)
        }

        fn i32_op(&mut self, b: usize, name: &str, attr: Attr, code: u32, args: &[V]) -> V {
            let i32t = self.m.int(32);
            self.op(b, name, attr, i32t, code, args)
        }

        fn first(&mut self, b: usize, x: V) -> V {
            self.i32_op(b, "waveReadLaneFirst.i32", Attr::NoUnwind, 118, &[x])
        }

        fn thread(&mut self, b: usize) -> V {
            let z = self.m.i32(0);
            self.i32_op(b, "threadId.i32", Attr::ReadNone, 93, &[z])
        }

        fn group(&mut self, b: usize) -> V {
            let z = self.m.i32(0);
            self.i32_op(b, "groupId.i32", Attr::ReadNone, 94, &[z])
        }

        fn store(&mut self, b: usize, v: V) {
            let z = self.m.i32(0);
            let void = self.m.void();
            self.op(b, "bufferStore.i32", Attr::NoUnwind, void, 69, &[z, v]);
        }

        /// A raw buffer handle from the heap at `index` (`per_lane`: marked
        /// as indexed per lane), annotated with `kind`.
        fn raw(&mut self, b: usize, index: V, per_lane: bool, kind: u32) -> V {
            let i32t = self.m.int(32);
            let handle = self.m.named_struct("dx.types.Handle", vec![i32t]);
            let props_ty = self
                .m
                .named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let (no, nu) = (self.m.bool(false), self.m.bool(per_lane));
            let h = self.op(
                b,
                "createHandleFromHeap",
                Attr::ReadNone,
                handle,
                218,
                &[index, no, nu],
            );
            let p = [self.m.i32(kind), self.m.i32(0)];
            let props = self.m.aggregate(props_ty, &p);
            self.op(
                b,
                "annotateHandle",
                Attr::ReadNone,
                handle,
                216,
                &[h, props],
            )
        }

        /// A raw buffer handle from binding range `t0..t7` at `index`,
        /// annotated with `kind`.
        fn bound(&mut self, b: usize, index: V, kind: u32) -> V {
            let (i32t, i8t) = (self.m.int(32), self.m.int(8));
            let handle = self.m.named_struct("dx.types.Handle", vec![i32t]);
            let bind_ty = self
                .m
                .named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
            let props_ty = self
                .m
                .named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let range = [self.m.i32(0), self.m.i32(7), self.m.i32(0), self.m.i8(0)];
            let bind = self.m.aggregate(bind_ty, &range);
            let no = self.m.bool(false);
            let h = self.op(
                b,
                "createHandleFromBinding",
                Attr::ReadNone,
                handle,
                217,
                &[bind, index, no],
            );
            let p = [self.m.i32(kind), self.m.i32(0)];
            let props = self.m.aggregate(props_ty, &p);
            self.op(
                b,
                "annotateHandle",
                Attr::ReadNone,
                handle,
                216,
                &[h, props],
            )
        }

        fn load(&mut self, b: usize, h: V, at: V) -> V {
            let i32t = self.m.int(32);
            let ret = self.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
            let undef = self.m.undef(i32t);
            let (mask, align) = (self.m.i8(1), self.m.i32(4));
            let r = self.op(
                b,
                "rawBufferLoad.i32",
                Attr::ReadOnly,
                ret,
                139,
                &[h, at, undef, mask, align],
            );
            self.m.extract(b, r, 0)
        }
    }

    fn calls(m: &Module, name: &str) -> usize {
        let reached = m.reached();
        (m.blocks.iter().enumerate())
            .filter(|(b, _)| reached[*b])
            .flat_map(|(_, blk)| &blk.body)
            .filter(|&&i| matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name.starts_with(name)))
            .count()
    }

    /// Whether the first lane's read of `v` stands in block `b`.
    fn read_of(m: &Module, b: usize, v: V) -> bool {
        m.blocks[b]
            .body
            .iter()
            .any(|&i| m.first_lane_of(V::Inst(i)) == Some(v))
    }

    /// The per-lane mark of the heap handles of block `b`.
    fn per_lane(m: &Module, b: usize) -> Vec<bool> {
        (m.blocks[b].body.iter())
            .filter_map(|&i| match &m.insts[i as usize].op {
                Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.createHandleFromHeap" => {
                    Some(m.int_k(args[3]) == Some((1, 1)))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn first_lane_reads_of_one_value_fold() {
        let mut k = kit();
        let b = k.b;
        let (tid, gid) = (k.thread(b), k.group(b));
        let one = k.m.i32(1);
        let g1 = k.m.bin(b, Bin::Add, gid, one);
        // A read-only raw buffer at the group's place, and a writable one.
        let h = k.raw(b, one, false, 11);
        let at = k.m.bin(b, Bin::Shl, g1, one);
        let ro = k.load(b, h, at);
        let w = k.raw(b, one, false, 11 | 0x1000);
        let rw = k.load(b, w, at);
        let per = k.load(b, h, tid);
        for v in [g1, ro, rw, tid, per] {
            let r = k.first(b, v);
            k.store(b, r);
        }
        k.m.terminate(b, Term::Ret);
        crate::emit::with_wave_uniform(true, || k.m.optimise(ALL));
        assert_eq!(calls(&k.m, "dx.op.waveReadLaneFirst"), 3);
        assert!(!read_of(&k.m, b, g1) && !read_of(&k.m, b, ro));
        assert!(read_of(&k.m, b, rw) && read_of(&k.m, b, tid) && read_of(&k.m, b, per));
        k.m.write();
    }

    #[test]
    fn handles_of_a_lane_chosen_binding_index_are_not_one_value() {
        let mut k = kit();
        let b = k.b;
        let (tid, gid) = (k.thread(b), k.group(b));
        let two = k.m.i32(2);
        // A read-only raw buffer in a binding range, at the group's place,
        // through the same view for every lane and through each lane's own.
        let fixed = k.bound(b, two, 11);
        let same = k.load(b, fixed, gid);
        let lane = k.m.bin(b, Bin::And, tid, two);
        let own = k.bound(b, lane, 11);
        let per = k.load(b, own, gid);
        for v in [same, per] {
            let r = k.first(b, v);
            k.store(b, r);
        }
        k.m.terminate(b, Term::Ret);
        crate::emit::with_wave_uniform(true, || k.m.optimise(ALL));
        assert!(!read_of(&k.m, b, same));
        assert!(read_of(&k.m, b, per));
        k.m.write();
    }

    /// Entry branches on `cond` to `left` and `right`, which meet at the
    /// returned join (a join of `a` from the left and `b` from the right).
    fn diamond(k: &mut Kit, from: usize, cond: V, a: V, b: V) -> (usize, V) {
        let (left, right, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(from, Term::CondBr(cond, left, right));
        k.m.terminate(left, Term::Br(join));
        k.m.terminate(right, Term::Br(join));
        let i32t = k.m.int(32);
        let p = k.m.phi(join, i32t);
        k.m.set_phi(p, vec![(a, left), (b, right)]);
        (join, p)
    }

    #[test]
    fn joins_after_a_branch_of_one_value_and_heap_indices() {
        let mut k = kit();
        let b = k.b;
        let (tid, gid) = (k.thread(b), k.group(b));
        let (z, five) = (k.m.i32(0), k.m.i32(5));
        let same = k.m.cmp(b, pred::NE, gid, z);
        let (u_join, u) = diamond(&mut k, b, same, gid, five);
        let r = k.first(u_join, u);
        k.store(u_join, r);
        let h = k.raw(u_join, u, true, 11);
        let x = k.load(u_join, h, z);
        k.store(u_join, x);
        let lane = k.m.cmp(u_join, pred::NE, tid, z);
        let (d_join, d) = diamond(&mut k, u_join, lane, gid, five);
        let r = k.first(d_join, d);
        k.store(d_join, r);
        let h = k.raw(d_join, d, true, 11);
        let x = k.load(d_join, h, z);
        k.store(d_join, x);
        k.m.terminate(d_join, Term::Ret);
        crate::emit::with_wave_uniform(true, || k.m.optimise(ALL));
        assert!(!read_of(&k.m, u_join, u) && read_of(&k.m, d_join, d));
        assert_eq!(per_lane(&k.m, u_join), [false]);
        assert_eq!(per_lane(&k.m, d_join), [true]);
    }

    /// A loop of `body` blocks from `entry`: the header `h` (a counter from
    /// 0 to the group's id), and the block after the loop. `lanes`: the
    /// loop also leaves where a lane's own condition says so.
    fn counted_loop(k: &mut Kit, lanes: bool) -> (usize, usize, V, V) {
        let entry = k.b;
        let (tid, gid) = (k.thread(entry), k.group(entry));
        let (h, latch, exit) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(entry, Term::Br(h));
        let i32t = k.m.int(32);
        let n = k.m.phi(h, i32t);
        let (z, one) = (k.m.i32(0), k.m.i32(1));
        let next = k.m.bin(h, Bin::Add, n, one);
        let more = k.m.cmp(h, pred::IULT, next, gid);
        k.m.terminate(h, Term::CondBr(more, latch, exit));
        let stay = if lanes {
            k.m.cmp(latch, pred::IULT, next, tid)
        } else {
            k.m.bool(true)
        };
        k.m.terminate(latch, Term::CondBr(stay, h, exit));
        k.m.set_phi(n, vec![(z, entry), (next, latch)]);
        (h, exit, n, next)
    }

    #[test]
    fn a_loop_its_lanes_leave_together_counts_as_one() {
        let mut k = kit();
        let (h, exit, n, next) = counted_loop(&mut k, false);
        let r = k.first(h, n);
        k.store(h, r);
        let r = k.first(exit, next);
        k.store(exit, r);
        k.m.terminate(exit, Term::Ret);
        crate::emit::with_wave_uniform(true, || k.m.optimise(ALL));
        assert_eq!(calls(&k.m, "dx.op.waveReadLaneFirst"), 0);
    }

    #[test]
    fn a_loop_its_lanes_leave_apart_counts_per_lane() {
        let mut k = kit();
        let (h, exit, n, _) = counted_loop(&mut k, true);
        let one = k.m.i32(1);
        // A wave sum in the loop is one value there, not after it.
        let sum = k.i32_op(h, "waveActiveOp.i32", Attr::NoUnwind, 119, &[one]);
        let r = k.first(h, sum);
        k.store(h, r);
        let r = k.first(exit, sum);
        k.store(exit, r);
        let r = k.first(h, n);
        k.store(h, r);
        k.m.terminate(exit, Term::Ret);
        crate::emit::with_wave_uniform(true, || k.m.optimise(ALL));
        assert!(!read_of(&k.m, h, sum));
        assert!(read_of(&k.m, exit, sum));
        assert!(read_of(&k.m, h, n), "a count some lanes leave early");
    }

    #[test]
    fn a_helper_lane_taking_its_own_value_keeps_one_value() {
        let mut k = kit();
        let entry = k.b;
        let (lp, exit) = (k.m.new_block(), k.m.new_block());
        k.m.terminate(entry, Term::Br(lp));
        let (i1t, i32t) = (k.m.int(1), k.m.int(32));
        let idx = k.m.phi(lp, i32t);
        let r = k.first(lp, idx);
        let helper = k.op(lp, "isHelperLane.i1", Attr::ReadOnly, i1t, 221, &[]);
        let sel = k.m.select(lp, helper, idx, r);
        let (z, one, eight) = (k.m.i32(0), k.m.i32(1), k.m.i32(8));
        let next = k.m.bin(lp, Bin::Add, sel, one);
        k.m.set_phi(idx, vec![(z, entry), (next, lp)]);
        let more = k.m.cmp(lp, pred::IULT, next, eight);
        k.m.terminate(lp, Term::CondBr(more, lp, exit));
        k.store(exit, next);
        k.m.terminate(exit, Term::Ret);
        crate::emit::with_wave_uniform(true, || k.m.optimise(ALL));
        assert_eq!(calls(&k.m, "dx.op.waveReadLaneFirst"), 0);
        assert_eq!(calls(&k.m, "dx.op.isHelperLane"), 0);
    }

    #[test]
    fn lanes_parted_and_met_again_inside_a_loop() {
        let mut k = kit();
        let entry = k.b;
        let (tid, gid) = (k.thread(entry), k.group(entry));
        let (h, body, t, f, latch, exit) = (
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
        );
        k.m.terminate(entry, Term::Br(h));
        let i32t = k.m.int(32);
        let n = k.m.phi(h, i32t);
        let (z, one) = (k.m.i32(0), k.m.i32(1));
        let r = k.first(h, n);
        let next = k.m.bin(h, Bin::Add, r, one);
        let more = k.m.cmp(h, pred::IULT, r, gid);
        k.m.terminate(h, Term::CondBr(more, body, exit));
        let lane = k.m.cmp(body, pred::EQ, tid, r);
        k.m.terminate(body, Term::CondBr(lane, t, f));
        k.store(t, r);
        k.m.terminate(t, Term::Br(latch));
        k.store(f, next);
        k.m.terminate(f, Term::Br(latch));
        k.m.terminate(latch, Term::Br(h));
        k.m.set_phi(n, vec![(z, entry), (next, latch)]);
        k.m.terminate(exit, Term::Ret);
        crate::emit::with_wave_uniform(true, || k.m.optimise(ALL));
        assert_eq!(calls(&k.m, "dx.op.waveReadLaneFirst"), 0);
    }

    #[test]
    fn the_lane_number_is_one_value_for_the_whole_run() {
        let mut k = kit();
        let entry = k.b;
        let next = k.m.new_block();
        let a = k.i32_op(entry, "waveGetLaneIndex", Attr::ReadOnly, 111, &[]);
        k.store(entry, a);
        k.m.terminate(entry, Term::Br(next));
        let b = k.i32_op(next, "waveGetLaneIndex", Attr::ReadOnly, 111, &[]);
        k.store(next, b);
        let _unread = k.i32_op(next, "waveGetLaneIndex", Attr::ReadOnly, 111, &[]);
        k.m.terminate(next, Term::Ret);
        crate::emit::with_wave_uniform(true, || k.m.optimise(ALL));
        assert_eq!(calls(&k.m, "dx.op.waveGetLaneIndex"), 1);
    }
}
