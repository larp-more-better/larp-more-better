//! Clean-up of a finished module before it is written: the lowering emits
//! one instruction after another as the console code names them, and
//! nothing stands between it and the driver's compiler. Every pass here is
//! exact: the module computes the same values and has the same effects for
//! every input.
//!
//! - [`DEAD`]: instructions without an effect whose result nothing reads
//!   are left out (the lowering computes every dword of every register a
//!   console instruction writes; a guarded write reads the register's old
//!   value whether anything reads the new one or not).
//! - [`FOLD`]: integer arithmetic on constants is done here, and identities
//!   (`x + 0`, `x & -1`, a select between a value and itself, a cast there
//!   and back, a join of one value) give their operand. Float arithmetic is
//!   left alone: `x + 0.0` and `x * 1.0` are not `x` for every `x`.
//! - [`REUSE`]: an instruction without an effect whose operands are those
//!   of an earlier one that every path to it has run gives that one's
//!   result (a descriptor handle made again in each block, an index clamped
//!   again, a register read as a float again).
//! - [`FACTS`]: in the blocks only one side of a branch leads to, the
//!   branch's condition is that side's constant, and so is what the
//!   condition was made of (both terms of an `and` that held, the opposite
//!   comparison). The lowering branches on a lane's condition and then
//!   guards each instruction behind the branch with the same condition.
//! - [`LOADS`]: within a block, a read of the same place as an earlier read
//!   gives that one's result while no store, atomic, barrier or other call
//!   with an effect stands between them (another thread's unsynchronised
//!   store may fall between any two reads or before both: the title's code
//!   cannot tell which).
//! - [`FIXED`]: a read of a buffer the program cannot change gives the
//!   result of the same read in a block above it (one every path to it has
//!   run), as a value without an effect does: in a program that stores to
//!   no buffer, every buffer read; in any program, the reads of the host's
//!   own tables (the lists of view slots, the views' shifts and strides).
//!   The handles and bounds made from a slot so read are then one value
//!   for [`REUSE`]. A read whose first place is inside a branch or a loop
//!   stays there. Not by the view's kind alone: a program can hold a
//!   writable view of memory its read-only views lie in (one of the whole
//!   graphics heap, where its constants are).
//!
//! Which passes run is `emit::shader_opt()` (`LARP_SHADER_OPT`), part of
//! the translation and so of the shader cache's key.

use std::hash::{Hash, Hasher};

use super::{
    Attr, Bin, Cast, Const, Func, FxHashMap, FxHasher, Inst, MdDef, Module, Op, Term, Ty, TypeDef,
    V, for_each_operand, pred, successors,
};
use crate::emit::shader::{ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES};

mod dom_waterfall;
mod finite_mul;
mod guarded_facts;
mod wave_uniform;

/// Dead-code elimination.
pub const DEAD: u32 = 1;
/// Constants folded, identities removed.
pub const FOLD: u32 = 2;
/// One instruction for one value.
pub const REUSE: u32 = 4;
/// What a branch taken says about its condition.
pub const FACTS: u32 = 8;
/// One read for one place within a block, while nothing is stored.
pub const LOADS: u32 = 16;
/// One read for one place of a buffer the program cannot change, over the
/// blocks above it.
pub const FIXED: u32 = 64;
/// Not a pass over the module: the lowering of a first-lane read in a
/// wave64 program run as two host waves skips the exchange that asks which
/// half has a lane where every lane is in EXEC (`lower.rs`,
/// `v_readfirstlane_b32`).
pub const FIRST: u32 = 32;
/// What a value's known bits decide of a clamp or a compare over it (metrofico BITS).
pub const BITS: u32 = 128;
/// Eliminates or narrows provably redundant `v_mul_legacy_f32` zero-guards
/// (moved off bit 128 to free bit 256; default OFF in Bank 0, Bank-1 `W9-PR1511`).
pub const FINITE_MUL: u32 = 256;
/// Exact integer algebraic identities (`x - x -> 0`, `x ^ x -> 0`, wrapping
/// `(x op k1) op k2` reassociation, chained same-direction shift collapse,
/// `(c ^ 1)` select flip, `select(c, k!=0, 0) != 0 -> c`, and commutative
/// integer `EQ`/`NE` value numbering; zero LICM).
pub const FOLD_IDENT: u32 = 512;
/// The passes over the module.
pub const MODULE: u32 = DEAD | FOLD | REUSE | FACTS | LOADS | FIXED | BITS | FOLD_IDENT;
/// Every pass.
pub const ALL: u32 = MODULE | FIRST;

/// What the instructions a module writes use, of the features a shader
/// declares by flag (the validator's "flags must match usage").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    /// A wave or quad operation.
    pub wave_ops: bool,
    /// A 64-bit integer, as a result or an operand.
    pub int64: bool,
    /// A typed load of several components from a UAV.
    pub typed_uav_loads: bool,
    /// A handle from the view heap.
    pub heap_views: bool,
    /// A handle from the sampler heap.
    pub heap_samplers: bool,
    /// A 64-bit atomic.
    pub atomic64: bool,
    pub raytracing_tier_1_1: bool,
}

const EMPTY_SLOT: u32 = u32::MAX;

/// Result of looking up (and inserting on miss) an instruction in [`InstSet`].
#[derive(Debug)]
enum Lookup {
    /// Identical earlier instruction already present in the set.
    Hit(V),
    /// Newly inserted with this hash (pass `(hash, inst_idx)` to [`InstSet::remove`]).
    Inserted(u64),
    /// Instruction kind is not value-numbered (Phi, Store, AtomicRmw, CmpXchg).
    Unkeyable,
}

/// Open-addressed hash set of instruction indices (`u32`) keyed by structural
/// value-numbering equality over `insts` and `types`, with backward-shift
/// deletion (zero tombstones, zero `Key`/`Vec<V>` heap allocations).
#[derive(Default)]
struct InstSet {
    slots: Vec<(u64, u32)>,
    len: usize,
}

#[inline]
fn inst_key_hash(insts: &[Inst], types: &[TypeDef], i: u32, fold_ident: bool) -> Option<u64> {
    let inst = &insts[i as usize];
    let mut h = FxHasher::default();
    match &inst.op {
        Op::Bin(op, a, b) => {
            // Integer sums, products and bit operations whichever way round;
            // float ones as written (which NaN an operation of two NaNs gives
            // is the hardware's choice by operand).
            let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                && matches!(types[inst.ty.0 as usize], TypeDef::Int(_));
            let (a, b) = if commutes && b < a { (*b, *a) } else { (*a, *b) };
            h.add(0);
            h.add(u64::from(*op as u8));
            a.hash(&mut h);
            b.hash(&mut h);
        }
        Op::Cast(op, v) => {
            h.add(1);
            h.add(u64::from(*op as u8));
            h.add(u64::from(inst.ty.0));
            v.hash(&mut h);
        }
        Op::Cmp(p, a, b) => {
            let (a, b) = if fold_ident && matches!(*p, pred::EQ | pred::NE) && b < a {
                (*b, *a)
            } else {
                (*a, *b)
            };
            h.add(2);
            h.add(u64::from(*p));
            a.hash(&mut h);
            b.hash(&mut h);
        }
        Op::Select(c, t, f) => {
            h.add(3);
            c.hash(&mut h);
            t.hash(&mut h);
            f.hash(&mut h);
        }
        Op::Extract(a, n) => {
            h.add(4);
            a.hash(&mut h);
            h.add(u64::from(*n));
        }
        Op::Call(f, args) => {
            h.add(5);
            h.add(u64::from(*f));
            h.add(args.len() as u64);
            for a in args {
                a.hash(&mut h);
            }
        }
        Op::Gep(ty, p, idx) => {
            h.add(6);
            h.add(u64::from(ty.0));
            p.hash(&mut h);
            h.add(idx.len() as u64);
            for x in idx {
                x.hash(&mut h);
            }
        }
        Op::Load(p) => {
            h.add(7);
            p.hash(&mut h);
        }
        _ => return None,
    }
    Some(h.finish())
}

#[inline]
fn inst_key_eq(
    insts: &[Inst],
    types: &[TypeDef],
    a_idx: u32,
    b_idx: u32,
    fold_ident: bool,
) -> bool {
    let ia = &insts[a_idx as usize];
    let ib = &insts[b_idx as usize];
    match (&ia.op, &ib.op) {
        (Op::Bin(op1, x1, y1), Op::Bin(op2, x2, y2)) => {
            if op1 != op2 {
                return false;
            }
            let c1 = matches!(op1, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                && matches!(types[ia.ty.0 as usize], TypeDef::Int(_));
            let c2 = matches!(op2, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                && matches!(types[ib.ty.0 as usize], TypeDef::Int(_));
            let (x1, y1) = if c1 && y1 < x1 { (*y1, *x1) } else { (*x1, *y1) };
            let (x2, y2) = if c2 && y2 < x2 { (*y2, *x2) } else { (*x2, *y2) };
            x1 == x2 && y1 == y2
        }
        (Op::Cast(op1, v1), Op::Cast(op2, v2)) => op1 == op2 && ia.ty == ib.ty && v1 == v2,
        (Op::Cmp(p1, x1, y1), Op::Cmp(p2, x2, y2)) => {
            if p1 != p2 {
                return false;
            }
            let comm = fold_ident && matches!(*p1, pred::EQ | pred::NE);
            let (x1, y1) = if comm && y1 < x1 { (*y1, *x1) } else { (*x1, *y1) };
            let (x2, y2) = if comm && y2 < x2 { (*y2, *x2) } else { (*x2, *y2) };
            x1 == x2 && y1 == y2
        }
        (Op::Select(c1, t1, f1), Op::Select(c2, t2, f2)) => c1 == c2 && t1 == t2 && f1 == f2,
        (Op::Extract(x1, n1), Op::Extract(x2, n2)) => x1 == x2 && n1 == n2,
        (Op::Call(f1, args1), Op::Call(f2, args2)) => f1 == f2 && args1 == args2,
        (Op::Gep(ty1, p1, idx1), Op::Gep(ty2, p2, idx2)) => {
            ty1 == ty2 && p1 == p2 && idx1 == idx2
        }
        (Op::Load(p1), Op::Load(p2)) => p1 == p2,
        _ => false,
    }
}

impl InstSet {
    fn grow(&mut self) {
        let new_cap = (self.slots.len() * 2).max(16);
        let mask = new_cap - 1;
        let mut next = vec![(0u64, EMPTY_SLOT); new_cap];
        for &(h, cur) in &self.slots {
            if cur == EMPTY_SLOT {
                continue;
            }
            let mut idx = (h as usize) & mask;
            while next[idx].1 != EMPTY_SLOT {
                idx = (idx + 1) & mask;
            }
            next[idx] = (h, cur);
        }
        self.slots = next;
    }

    fn get_or_insert(
        &mut self,
        insts: &[Inst],
        types: &[TypeDef],
        i: u32,
        fold_ident: bool,
    ) -> Lookup {
        let Some(hash) = inst_key_hash(insts, types, i, fold_ident) else {
            return Lookup::Unkeyable;
        };
        if !self.slots.is_empty() {
            let mask = self.slots.len() - 1;
            let mut idx = (hash as usize) & mask;
            loop {
                let (h, cur) = self.slots[idx];
                if cur == EMPTY_SLOT {
                    if (self.len + 1) * 10 < self.slots.len() * 7 {
                        self.slots[idx] = (hash, i);
                        self.len += 1;
                        return Lookup::Inserted(hash);
                    }
                    break;
                }
                if h == hash && inst_key_eq(insts, types, cur, i, fold_ident) {
                    return Lookup::Hit(V::Inst(cur));
                }
                idx = (idx + 1) & mask;
            }
        }
        self.grow();
        let mask = self.slots.len() - 1;
        let mut idx = (hash as usize) & mask;
        while self.slots[idx].1 != EMPTY_SLOT {
            idx = (idx + 1) & mask;
        }
        self.slots[idx] = (hash, i);
        self.len += 1;
        Lookup::Inserted(hash)
    }

    fn remove(&mut self, hash: u64, i: u32) {
        if self.slots.is_empty() {
            return;
        }
        let mask = self.slots.len() - 1;
        let mut idx = (hash as usize) & mask;
        loop {
            let cur = self.slots[idx].1;
            debug_assert_ne!(cur, EMPTY_SLOT, "InstSet::remove of absent entry");
            if cur == EMPTY_SLOT {
                return;
            }
            if cur == i {
                break;
            }
            idx = (idx + 1) & mask;
        }
        let mut hole = idx;
        let mut next = (hole + 1) & mask;
        loop {
            let (h, cur) = self.slots[next];
            if cur == EMPTY_SLOT {
                break;
            }
            let ideal = (h as usize) & mask;
            let dist_hole = hole.wrapping_sub(ideal) & mask;
            let dist_next = next.wrapping_sub(ideal) & mask;
            if dist_hole < dist_next {
                self.slots[hole] = (h, cur);
                hole = next;
            }
            next = (next + 1) & mask;
        }
        self.slots[hole] = (0, EMPTY_SLOT);
        self.len -= 1;
    }

    #[inline]
    fn clear(&mut self) {
        if self.len > 0 {
            self.slots.fill((0, EMPTY_SLOT));
            self.len = 0;
        }
    }
}

/// Precomputed per-function flags for [`Module::merge`]'s [`FIXED`] pass so
/// instruction loops compare integer IDs instead of matching `dx.op.` strings.
struct FixedFuncs {
    buf_load: Vec<bool>,
    annotate: Option<u32>,
    binding: Option<u32>,
}

/// Unsigned range and known-zero bit summary for 32-bit integers (`W10-PR3510`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IntInfo {
    /// Bit `k` is 1 when bit `k` of the runtime value is known to be 0.
    zeros: u32,
    /// Inclusive unsigned upper bound.
    max: u32,
}

impl IntInfo {
    const UNKNOWN: Self = Self {
        zeros: 0,
        max: u32::MAX,
    };

    fn exact(k: u32) -> Self {
        Self { zeros: !k, max: k }
    }

    fn join(a: Self, b: Self) -> Self {
        Self {
            zeros: a.zeros & b.zeros,
            max: a.max.max(b.max),
        }
    }

    fn normalized(self) -> Self {
        let max = self.max.min(!self.zeros);
        let mask_hi = u32::MAX.checked_shr(max.leading_zeros()).unwrap_or(0);
        let zeros = self.zeros | !mask_hi;
        Self { zeros, max }
    }
}

/// Memory/side-effect domain invalidated by an [`Effect::Writes`] instruction (`W10-PR3510`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteDomain {
    None,
    Lds,
    Res,
    Lanes,
    LdsAndRes,
    All,
}

/// Precomputed per-function category for [`Module::usage`].
#[derive(Clone, Copy)]
enum UsageCall {
    Other,
    Wave,
    Heap,
    Atomic64,
    RayQuery,
    AnnotateHandle,
    TypedLoad,
}

/// The blocks reached from the entry, each after the blocks that dominate
/// it, and each block's children in the dominator tree.
struct Tree {
    order: Vec<usize>,
    children: Vec<Vec<usize>>,
    /// Per block: the reached blocks that branch to it, once per edge.
    preds: Vec<Vec<usize>>,
    /// Immediate dominator per block (`usize::MAX` if unreachable).
    idom: Vec<usize>,
}

pub(super) fn dominates(idom: &[usize], a: usize, mut b: usize) -> bool {
    if a == usize::MAX || b == usize::MAX {
        return false;
    }
    loop {
        if b == a {
            return true;
        }
        if b == 0 {
            return false;
        }
        let d = *idom.get(b).unwrap_or(&usize::MAX);
        if d == b || d == usize::MAX {
            return false;
        }
        b = d;
    }
}

/// The comparison that holds exactly when `p` does not (floats 0-15,
/// integers 32-41).
fn opposite(p: u8) -> u8 {
    match p {
        0..=15 => 15 - p,
        pred::EQ => pred::NE,
        pred::NE => pred::EQ,
        pred::IUGT => pred::IULE,
        pred::IULE => pred::IUGT,
        pred::IUGE => pred::IULT,
        pred::IULT => pred::IUGE,
        pred::SGT => pred::SLE,
        pred::SLE => pred::SGT,
        pred::SGE => pred::SLT,
        _ => pred::SGE,
    }
}

/// What holds in the block being walked: values that are a known bit there
/// (direct-indexed by instruction ID: `0 = unknown, 1 = false, 2 = true`), and
/// comparisons (by their operands) with a known outcome, backed by flat undo
/// stacks to avoid per-block heap allocations during the dominator-tree walk.
struct Facts {
    bits: Vec<u8>,
    bits_undo: Vec<u32>,
    compares: FxHashMap<(u8, V, V), bool>,
    compares_undo: Vec<(u8, V, V)>,
}

impl Facts {
    fn new(num_insts: usize) -> Self {
        Self {
            bits: vec![0; num_insts],
            bits_undo: Vec::new(),
            compares: FxHashMap::default(),
            compares_undo: Vec::new(),
        }
    }
}

/// `dx.op.binary`'s opcode of the unsigned minimum.
const UMIN: u64 = 40;

/// [`BITS`]: what is known of a 32-bit value before the program runs: the
/// bits that are 0 in it, the bits that are 1, and the most it is as an
/// unsigned number. (The least it is: `ones`.)
#[derive(Clone, Copy)]
struct Known {
    zeros: u32,
    ones: u32,
    most: u32,
}

impl Known {
    const NOTHING: Known = Known { zeros: 0, ones: 0, most: u32::MAX };

    fn of(k: u32) -> Self {
        Known { zeros: !k, ones: k, most: k }
    }

    fn tightened(self) -> Self {
        let most = self.most.min(!self.zeros);
        let above = if most == 0 { u32::MAX } else { !(u32::MAX >> most.leading_zeros()) };
        Known { zeros: self.zeros | above, ones: self.ones, most }
    }
}

fn mask(bits: u32) -> u64 {
    if bits >= 64 { !0 } else { (1 << bits) - 1 }
}

/// `x` of `bits` bits as a signed number.
fn signed(bits: u32, x: u64) -> i64 {
    if bits < 64 && x >> (bits - 1) & 1 != 0 {
        (x | !mask(bits)) as i64
    } else {
        x as i64
    }
}

/// What `v` stands for after the replacements so far.
fn resolve(repl: &[Option<V>], mut v: V) -> V {
    while let V::Inst(i) = v {
        match repl[i as usize] {
            Some(r) => v = r,
            None => break,
        }
    }
    v
}

/// Replaces every value `op` reads by `f` of it.
fn map_operands(op: &mut Op, mut f: impl FnMut(V) -> V) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            *a = f(*a);
            *b = f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => *v = f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            *a = f(*a);
            *b = f(*b);
            *c = f(*c);
        }
        Op::Call(_, args) => args.iter_mut().for_each(|a| *a = f(*a)),
        Op::Phi(inc) => inc.iter_mut().for_each(|x| x.0 = f(x.0)),
        Op::Gep(_, p, idx) => {
            *p = f(*p);
            idx.iter_mut().for_each(|i| *i = f(*i));
        }
    }
}

/// What a call does besides returning its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    /// Nothing, and the result depends on the arguments alone for the whole
    /// run of the shader (arithmetic, handles, inputs, constant buffers,
    /// resource sizes).
    Pure,
    /// Nothing, but the result depends on memory a store may change
    /// (buffer and texture reads).
    Reads,
    /// Nothing, but the result depends on which lanes run the instruction
    /// (wave and quad operations).
    Lanes,
    /// Stores, atomics, barriers, outputs, discards: always kept.
    Writes,
}

pub(super) fn effect(f: &Func) -> Effect {
    let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
    match f.attr {
        Some(Attr::ReadNone) => Effect::Pure,
        // A shader cannot write a constant buffer or resize a resource.
        Some(Attr::ReadOnly)
            if name.starts_with("cbufferLoadLegacy")
                || name.starts_with("getDimensions")
                || (crate::emit::wave_uniform_enabled() && name == "waveGetLaneIndex") =>
        {
            Effect::Pure
        }
        Some(Attr::ReadOnly) if name.starts_with("wave") => Effect::Lanes,
        Some(Attr::ReadOnly) => Effect::Reads,
        // Declared with the attribute of calls that have effects, and have
        // none: they read the other lanes' values.
        _ if name.starts_with("wave") || name.starts_with("quad") => Effect::Lanes,
        _ => Effect::Writes,
    }
}

impl Module {
    /// Runs the clean-up passes named in `passes` ([`ALL`]: every one).
    pub(crate) fn optimise(&mut self, passes: u32) {
        let pr3510 = crate::emit::w10_pr3510_enabled();
        if passes & (FOLD | FOLD_IDENT | REUSE | FACTS | LOADS | FIXED | BITS) != 0 {
            // Values merged in one round can make two joins the same in
            // the next (a loop's registers that only go round), and a
            // branch that goes one way leaves blocks with one way in.
            let rounds = if pr3510 { 8 } else { 4 };
            for _ in 0..rounds {
                let mut changed = self.merge(passes);
                if crate::emit::dom_loads_waterfall_enabled() {
                    changed |= self.dom_raw_srv_loads();
                }
                if passes & FOLD != 0 {
                    if crate::emit::w10_pr3883_enabled() {
                        changed |= self.retype_float_phis();
                    }
                    if crate::emit::w10_pr3887_enabled() {
                        changed |= self.simplify_guarded_uses();
                    }
                    changed |= self.prune();
                    if crate::emit::wave_uniform_enabled() {
                        changed |= self.fold_uniform_wave_reads();
                    }
                    if crate::emit::dom_loads_waterfall_enabled() {
                        changed |= self.collapse_invariant_wave_waterfalls();
                    }
                }
                if !changed {
                    break;
                }
            }
            if passes & LOADS != 0 && pr3510 && self.vectorize_raw_loads_pr3510() {
                self.merge(passes);
                if passes & FOLD != 0 {
                    self.prune();
                }
            }
        }
        if crate::emit::t253_bypass_enabled() {
            self.sink_t253_shifts();
        }
        if crate::emit::load_vectorize_align_enabled() {
            self.optimize_raw_loads_and_alignment(passes);
        }
        if crate::emit::dom_loads_waterfall_enabled() {
            self.dedup_barriers();
        }
        if ((crate::emit::finite_mul_enabled() && passes != 0) || passes & FINITE_MUL != 0)
            && self.simplify_legacy_mul()
            && passes & (FOLD | FOLD_IDENT | REUSE | FACTS | LOADS | FIXED | BITS) != 0
        {
            self.merge(passes);
        }
        if passes & DEAD != 0 {
            self.drop_dead();
        }
        if pr3510 {
            self.mark_pr3510_reciprocals();
        }
    }

    /// Runs ONLY the requested `DEAD` and/or `FOLD` cleanup passes (`passes & (DEAD | FOLD)`),
    /// without re-running structural passes (`sink_t253_shifts`).
    pub(crate) fn optimise_cleanup(&mut self, passes: u32) {
        let cleanup = passes & (DEAD | FOLD);
        if cleanup == 0 {
            return;
        }
        if cleanup & FOLD != 0 {
            for _ in 0..4 {
                let mut changed = self.merge(FOLD);
                changed |= self.prune();
                if !changed {
                    break;
                }
            }
        }
        if cleanup & DEAD != 0 {
            self.drop_dead();
        }
    }

    /// Per function: what a call of it does.
    pub(super) fn effects(&self) -> Vec<Effect> {
        self.funcs.iter().map(effect).collect()
    }

    /// The blocks reached from the entry.
    pub(super) fn reached(&self) -> Vec<bool> {
        let mut seen = vec![false; self.blocks.len()];
        if self.blocks.is_empty() {
            return seen;
        }
        let mut stack = vec![0usize];
        seen[0] = true;
        while let Some(b) = stack.pop() {
            for &s in successors(self.blocks[b].term).iter() {
                if !seen[s] {
                    seen[s] = true;
                    stack.push(s);
                }
            }
        }
        seen
    }

    fn dominator_tree(&self) -> Tree {
        let n = self.blocks.len();
        let succs = |b: usize| successors(self.blocks[b].term);
        // Reverse postorder, as `write` lays the blocks out.
        let mut seen = vec![false; n];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let order = post;
        let mut number = vec![usize::MAX; n];
        for (k, &b) in order.iter().enumerate() {
            number[b] = k;
        }
        let mut preds = vec![Vec::new(); n];
        for &b in &order {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        // Immediate dominators (Cooper, Harvey and Kennedy's iteration).
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &order[1..] {
                let mut new = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    if new == usize::MAX {
                        new = p;
                        continue;
                    }
                    let (mut x, mut y) = (p, new);
                    while x != y {
                        while number[x] > number[y] {
                            x = idom[x];
                        }
                        while number[y] > number[x] {
                            y = idom[y];
                        }
                    }
                    new = x;
                }
                if idom[b] != new {
                    idom[b] = new;
                    changed = true;
                }
            }
        }
        let mut children = vec![Vec::new(); n];
        for &b in &order[1..] {
            children[idom[b]].push(b);
        }
        Tree {
            order,
            children,
            preds,
            idom,
        }
    }

    /// Notes that `v` (an i1) is `holds` in the block being walked, and what
    /// follows from it for the values `v` was made of.
    fn learn(&self, v: V, holds: bool, facts: &mut Facts, depth: u32) {
        let V::Inst(i) = v else { return };
        if facts.bits[i as usize] != 0 {
            return;
        }
        facts.bits[i as usize] = if holds { 2 } else { 1 };
        facts.bits_undo.push(i);
        if depth == 0 {
            return;
        }
        match self.insts[i as usize].op {
            // Both terms of an `and` that holds hold; neither of an `or`
            // that does not.
            Op::Bin(Bin::And, a, b) if holds => {
                self.learn(a, true, facts, depth - 1);
                self.learn(b, true, facts, depth - 1);
            }
            Op::Bin(Bin::Or, a, b) if !holds => {
                self.learn(a, false, facts, depth - 1);
                self.learn(b, false, facts, depth - 1);
            }
            Op::Bin(Bin::Xor, a, b) => {
                let (x, k) = match (self.int_k(a), self.int_k(b)) {
                    (None, Some((1, k))) => (a, k),
                    (Some((1, k)), None) => (b, k),
                    _ => return,
                };
                self.learn(x, holds != (k != 0), facts, depth - 1);
            }
            // The opposite comparison of the same operands.
            Op::Cmp(p, a, b) => {
                let key = (opposite(p), a, b);
                if let std::collections::hash_map::Entry::Vacant(e) = facts.compares.entry(key) {
                    e.insert(!holds);
                    facts.compares_undo.push(key);
                }
            }
            _ => {}
        }
    }

    fn int_bits(&self, ty: Ty) -> Option<u32> {
        match self.types[ty.0 as usize] {
            TypeDef::Int(bits) => Some(bits),
            _ => None,
        }
    }

    /// Whether constant `v` (`from -> to`) can be bitcast without emitting an instruction.
    fn can_const_bitcast(&self, v: V, from: Ty, to: Ty) -> bool {
        let V::Const(c) = v else { return false };
        let Some(to_ty) = self.types.get(to.0 as usize) else {
            return false;
        };
        let to_float = matches!(to_ty, TypeDef::Float);
        let to_half = matches!(to_ty, TypeDef::Half);
        match self.consts.get(c as usize).map(|(_, k)| k) {
            Some(Const::Int(bits)) if to_float && self.int_bits(from) == Some(32) => {
                let b32 = *bits as u32;
                !((b32 & 0x7fc0_0000) == 0x7f80_0000 && (b32 & 0x003f_ffff) != 0)
            }
            Some(Const::Int(_)) if to_half && self.int_bits(from) == Some(16) => true,
            Some(Const::Float(_)) if self.int_bits(to) == Some(32) => true,
            Some(Const::Half(_)) if self.int_bits(to) == Some(16) => true,
            Some(Const::Undef) => true,
            _ => false,
        }
    }

    /// Whether `v` (`from -> to`) can be reinterpreted without emitting a bitcast instruction.
    fn can_free_bitcast(&self, v: V, from: Ty, to: Ty) -> bool {
        if let V::Inst(j) = v
            && let Op::Cast(Cast::Bitcast, z) = self.insts[j as usize].op
            && self.type_of(z) == to
        {
            return true;
        }
        self.can_const_bitcast(v, from, to)
    }

    /// Constant bitcast `from -> to` without emitting an instruction,
    /// rejecting signaling-NaN integer bit patterns into `f32`.
    fn const_bitcast(&mut self, v: V, from: Ty, to: Ty) -> Option<V> {
        let V::Const(c) = v else { return None };
        let to_ty = self.types.get(to.0 as usize)?;
        let to_float = matches!(to_ty, TypeDef::Float);
        let to_half = matches!(to_ty, TypeDef::Half);
        match self.consts.get(c as usize)?.1 {
            Const::Int(bits) if to_float && self.int_bits(from) == Some(32) => {
                let b32 = bits as u32;
                if (b32 & 0x7fc0_0000) == 0x7f80_0000 && (b32 & 0x003f_ffff) != 0 {
                    return None;
                }
                Some(self.f32(b32))
            }
            Const::Int(bits) if to_half && self.int_bits(from) == Some(16) => {
                Some(self.f16(bits as u16))
            }
            Const::Float(bits) if self.int_bits(to) == Some(32) => {
                Some(self.int_const(to, i64::from(bits as i32)))
            }
            Const::Half(bits) if self.int_bits(to) == Some(16) => {
                Some(self.int_const(to, i64::from(bits as i16)))
            }
            Const::Undef => Some(self.undef(to)),
            _ => None,
        }
    }

    /// Reinterprets `v` (`from -> to`) for free when `v` is an inverse bitcast
    /// from `to` or a bitcastable constant.
    fn free_bitcast(&mut self, v: V, from: Ty, to: Ty) -> Option<V> {
        if let V::Inst(j) = v
            && let Op::Cast(Cast::Bitcast, z) = self.insts[j as usize].op
            && self.type_of(z) == to
        {
            return Some(z);
        }
        self.const_bitcast(v, from, to)
    }

    /// An integer constant's width and value (the bits of that width).
    pub(crate) fn int_k(&self, v: V) -> Option<(u32, u64)> {
        let V::Const(i) = v else { return None };
        let (ty, Const::Int(x)) = &self.consts[i as usize] else {
            return None;
        };
        let bits = self.int_bits(*ty)?;
        Some((bits, *x as u64 & mask(bits)))
    }

    #[cfg(test)]
    pub(crate) fn bin_const_count(&self, target: Bin, rhs: u64) -> usize {
        self.blocks
            .iter()
            .flat_map(|b| &b.body)
            .filter(|&&i| {
                matches!(
                    self.insts[i as usize].op,
                    Op::Bin(op, _, k) if op == target && self.int_k(k).is_some_and(|(_, v)| v == rhs)
                )
            })
            .count()
    }

    /// Returns `(entry_lshr5_for_base, load_offsets)` for a hoisted entry-block
    /// `base_byte = (user_data >> 5) << 2` in the post-optimisation IR:
    /// - `entry_lshr5_for_base`: `1` iff the entry block retains `base_byte = Shl(slot, 2)`
    ///   fed directly by `slot = LShr(_, 5)` in the entry block.
    /// - `load_offsets`: sorted, deduplicated constant byte offsets `k` observed on
    ///   actual `dx.op.rawBufferLoad.*` calls reading `table_handle` (`t<SLOT_TABLES>`)
    ///   whose byte-offset operand (unwrapping `Shader::op`'s `UMin(..., 0x7fff_ffc0)`
    ///   bounds clamp) is `base_byte` (`k = 0`) or `Add(base_byte, k)`.
    #[cfg(test)]
    pub(crate) fn entry_table_base_stats(
        &self,
        base_byte: V,
        table_handle: Option<V>,
    ) -> (usize, Vec<u32>) {
        let V::Inst(base_id) = base_byte else {
            return (0, Vec::new());
        };
        let entry = &self.blocks[0].body;
        let entry_lshr5 = if entry.contains(&base_id)
            && let Op::Bin(Bin::Shl, V::Inst(slot_id), k2) = self.insts[base_id as usize].op
            && self.int_k(k2).is_some_and(|(_, v)| v == 2)
            && entry.contains(&slot_id)
            && let Op::Bin(Bin::LShr, _, k5) = self.insts[slot_id as usize].op
            && self.int_k(k5).is_some_and(|(_, v)| v == 5)
        {
            1
        } else {
            0
        };
        let Some(handle) = table_handle else {
            return (entry_lshr5, Vec::new());
        };
        let mut offsets: Vec<u32> = self
            .blocks
            .iter()
            .flat_map(|b| &b.body)
            .filter_map(|&i| {
                let Op::Call(f, args) = &self.insts[i as usize].op else {
                    return None;
                };
                if !self.funcs[*f as usize]
                    .name
                    .starts_with("dx.op.rawBufferLoad")
                    || args.get(1) != Some(&handle)
                {
                    return None;
                }
                let mut byte_arg = *args.get(2)?;
                // `Shader::op` wraps `rawBufferLoad` byte offsets in
                // `dx.op.binary.i32(40 /* UMin */, byte, 0x7fff_ffc0)`.
                if let V::Inst(clamp_id) = byte_arg
                    && let Op::Call(cf, cargs) = &self.insts[clamp_id as usize].op
                    && self.funcs[*cf as usize].name == "dx.op.binary.i32"
                    && cargs.len() == 3
                    && self.int_k(cargs[0]).is_some_and(|(_, op)| op == 40)
                    && self.int_k(cargs[2]).is_some_and(|(_, m)| m == 0x7fff_ffc0)
                {
                    byte_arg = cargs[1];
                }
                if byte_arg == base_byte {
                    return Some(0);
                }
                let V::Inst(add_id) = byte_arg else {
                    return None;
                };
                match self.insts[add_id as usize].op {
                    Op::Bin(Bin::Add, a, b) if a == base_byte => {
                        self.int_k(b).map(|(_, v)| v as u32)
                    }
                    Op::Bin(Bin::Add, a, b) if b == base_byte => {
                        self.int_k(a).map(|(_, v)| v as u32)
                    }
                    _ => None,
                }
            })
            .collect();
        offsets.sort_unstable();
        offsets.dedup();
        (entry_lshr5, offsets)
    }

    /// The constant `x` of the integer type `ty`, kept sign-extended as
    /// [`Module::i32`] and [`Module::bool`] keep theirs.
    fn k(&mut self, ty: Ty, bits: u32, x: u64) -> V {
        self.int_const(ty, signed(bits, x & mask(bits)))
    }

    /// Whether 32-bit integer value `v` is provably zero in bits `16..31`.
    fn fits_in_u16(&self, v: V) -> bool {
        if self.int_bits(self.type_of(v)) != Some(32) {
            return false;
        }
        if let Some((_, k)) = self.int_k(v) {
            return k <= 0xFFFF;
        }
        let V::Inst(i) = v else { return false };
        match self.insts[i as usize].op {
            Op::Cast(Cast::ZExt, u) => self.int_bits(self.type_of(u)).is_some_and(|b| b <= 16),
            Op::Bin(Bin::And, a, b) => {
                self.int_k(a).is_some_and(|(_, k)| k <= 0xFFFF)
                    || self.int_k(b).is_some_and(|(_, k)| k <= 0xFFFF)
            }
            Op::Bin(Bin::LShr, _, sh) => self.int_k(sh).is_some_and(|(_, k)| k >= 16),
            _ => false,
        }
    }

    /// Whether 32-bit integer value `v` is provably zero in bits `0..15`.
    fn has_zero_low_16(&self, v: V) -> bool {
        if self.int_bits(self.type_of(v)) != Some(32) {
            return false;
        }
        if let Some((_, k)) = self.int_k(v) {
            return (k & 0xFFFF) == 0;
        }
        let V::Inst(i) = v else { return false };
        match self.insts[i as usize].op {
            Op::Bin(Bin::Shl, _, sh) => self.int_k(sh).is_some_and(|(_, k)| k >= 16),
            Op::Bin(Bin::And, a, b) => {
                self.int_k(a).is_some_and(|(_, k)| (k & 0xFFFF) == 0)
                    || self.int_k(b).is_some_and(|(_, k)| (k & 0xFFFF) == 0)
            }
            _ => false,
        }
    }

    /// If 32-bit `v` combines a low-16 payload with a high-16-only operand via `or`/`xor`/`add`,
    /// returns the low-16 operand.
    fn strip_high_16_half(&self, v: V) -> Option<V> {
        if self.int_bits(self.type_of(v)) != Some(32) {
            return None;
        }
        let V::Inst(oi) = v else { return None };
        let Op::Bin(Bin::Or | Bin::Xor | Bin::Add, a, b) = self.insts[oi as usize].op else {
            return None;
        };
        if self.has_zero_low_16(b) {
            Some(a)
        } else if self.has_zero_low_16(a) {
            Some(b)
        } else {
            None
        }
    }

    /// Extracts `(lo, hi)` when 32-bit `v` packs a u16-bounded low half and a `<< 16` high half.
    fn split_packed_halves(&self, v: V) -> Option<(V, V)> {
        if self.int_bits(self.type_of(v)) != Some(32) {
            return None;
        }
        let V::Inst(oi) = v else { return None };
        let Op::Bin(Bin::Or | Bin::Xor | Bin::Add, a, b) = self.insts[oi as usize].op else {
            return None;
        };
        if let V::Inst(si) = b
            && let Op::Bin(Bin::Shl, hi, sh) = self.insts[si as usize].op
            && self.int_k(sh).is_some_and(|(_, k)| k == 16)
            && self.fits_in_u16(a)
        {
            return Some((a, hi));
        }
        if let V::Inst(si) = a
            && let Op::Bin(Bin::Shl, hi, sh) = self.insts[si as usize].op
            && self.int_k(sh).is_some_and(|(_, k)| k == 16)
            && self.fits_in_u16(b)
        {
            return Some((b, hi));
        }
        None
    }

    /// If `v`'s low 16 bits are directly the bit representation of a `half` value `h`
    /// (`zext(bitcast(h to i16) to i32)` possibly masked with `0xFFFF` or ORed with `<< 16`),
    /// returns `Some(h)`.
    fn unwrap_low_half(&self, mut v: V) -> Option<V> {
        for _ in 0..4 {
            let V::Inst(i) = v else { return None };
            match self.insts[i as usize].op {
                Op::Cast(Cast::ZExt, u) => {
                    if self.int_bits(self.type_of(u)) != Some(16) {
                        return None;
                    }
                    let V::Inst(bi) = u else { return None };
                    if let Op::Cast(Cast::Bitcast, h) = self.insts[bi as usize].op
                        && matches!(self.types[self.type_of(h).0 as usize], TypeDef::Half)
                    {
                        return Some(h);
                    }
                    return None;
                }
                Op::Bin(Bin::And, a, b) => {
                    if self.int_k(b).is_some_and(|(_, k)| k & 0xFFFF == 0xFFFF) {
                        v = a;
                    } else if self.int_k(a).is_some_and(|(_, k)| k & 0xFFFF == 0xFFFF) {
                        v = b;
                    } else {
                        return None;
                    }
                }
                Op::Bin(Bin::Or | Bin::Xor | Bin::Add, ..) => {
                    v = self.strip_high_16_half(v)?;
                }
                _ => return None,
            }
        }
        None
    }

    /// Whether a `half` value is provably not a signalling NaN (so `fptrunc(fpext(h))` is
    /// bit-identical without needing a NaN-quieting instruction).
    fn is_quiet_half(&self, h: V) -> bool {
        match h {
            V::Const(c) => match self.consts[c as usize].1 {
                Const::Half(bits) => (bits & 0x7FFF) <= 0x7C00 || (bits & 0x0200) != 0,
                _ => false,
            },
            V::Inst(i) => matches!(self.insts[i as usize].op, Op::Cast(Cast::FpTrunc, _)),
            _ => false,
        }
    }

    /// The value instruction `i` is known to have without it, if any: a
    /// constant or an earlier value. May instead give `i` simpler operands
    /// (`changed` says so).
    #[cfg(test)]
    fn simplify(&mut self, i: u32, changed: &mut bool) -> Option<V> {
        self.simplify_with(i, true, false, &[], changed)
    }

    fn simplify_with(
        &mut self,
        i: u32,
        fold: bool,
        fold_ident: bool,
        infos: &[IntInfo],
        changed: &mut bool,
    ) -> Option<V> {
        let pr3510 = fold && crate::emit::w10_pr3510_enabled();
        let f16_intrinsic = fold
            && crate::emit::mesh_f16_intrinsic_sram_enabled()
            && self.types.iter().any(|t| matches!(t, TypeDef::Half | TypeDef::Int(16)));
        let ty = self.insts[i as usize].ty;
        match self.insts[i as usize].op.clone() {
            Op::Bin(op, a, b) => {
                if pr3510 && matches!(self.types[ty.0 as usize], TypeDef::Float) {
                    let neg_of = |v: V| -> Option<V> {
                        let V::Inst(j) = v else { return None };
                        let Op::Bin(Bin::Sub, z, x) = self.insts[j as usize].op else {
                            return None;
                        };
                        let V::Const(c) = z else { return None };
                        matches!(self.consts[c as usize].1, Const::Float(0x8000_0000)).then_some(x)
                    };
                    let is_neg_zero = |v: V| -> bool {
                        let V::Const(c) = v else { return false };
                        matches!(self.consts[c as usize].1, Const::Float(0x8000_0000))
                    };
                    match op {
                        Bin::Sub if is_neg_zero(a) => {
                            if let Some(x) = neg_of(b) {
                                return Some(x);
                            }
                        }
                        Bin::Sub => {
                            if let Some(nb) = neg_of(b) {
                                self.insts[i as usize].op = Op::Bin(Bin::Add, a, nb);
                                *changed = true;
                                return None;
                            }
                        }
                        Bin::Add => {
                            if let Some(nb) = neg_of(b) {
                                self.insts[i as usize].op = Op::Bin(Bin::Sub, a, nb);
                                *changed = true;
                                return None;
                            }
                            if let Some(na) = neg_of(a) {
                                self.insts[i as usize].op = Op::Bin(Bin::Sub, b, na);
                                *changed = true;
                                return None;
                            }
                        }
                        _ => {}
                    }
                    return None;
                }
                // Floats: `x + 0.0`, `x * 1.0` and the like are not `x` for
                // every `x` (a negative zero, a signalling NaN).
                let bits = self.int_bits(ty)?;
                let (ka, kb) = (self.int_k(a).map(|k| k.1), self.int_k(b).map(|k| k.1));
                let all = mask(bits);
                if fold && let (Some(x), Some(y)) = (ka, kb) {
                    // A shift by the width or more and a division by zero
                    // have no defined result: left as they are.
                    let amount = u32::try_from(y).ok().filter(|&y| y < bits);
                    let r = match op {
                        Bin::Add => x.wrapping_add(y),
                        Bin::Sub => x.wrapping_sub(y),
                        Bin::Mul => x.wrapping_mul(y),
                        Bin::And => x & y,
                        Bin::Or => x | y,
                        Bin::Xor => x ^ y,
                        Bin::Shl => x << amount?,
                        Bin::LShr => x >> amount?,
                        Bin::AShr => (signed(bits, x) >> amount?) as u64,
                        Bin::UDiv if y != 0 => x / y,
                        Bin::URem if y != 0 => x % y,
                        _ => return None,
                    };
                    return Some(self.k(ty, bits, r));
                }
                if fold {
                    let basic = match (op, ka, kb) {
                        (
                            Bin::Add | Bin::Sub | Bin::Or | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr,
                            _,
                            Some(0),
                        ) => Some(a),
                        (Bin::Add | Bin::Or | Bin::Xor, Some(0), _) => Some(b),
                        (Bin::Mul | Bin::UDiv, _, Some(1)) => Some(a),
                        (Bin::Mul, Some(1), _) => Some(b),
                        (Bin::Mul | Bin::And, _, Some(0)) => Some(b),
                        (Bin::Mul | Bin::And, Some(0), _) => Some(a),
                        (Bin::And, _, Some(m)) if m == all => Some(a),
                        (Bin::And, Some(m), _) if m == all => Some(b),
                        (Bin::Or, _, Some(m)) if m == all => Some(b),
                        (Bin::Or, Some(m), _) if m == all => Some(a),
                        (Bin::And, None, Some(m))
                            if f16_intrinsic
                                && m & 0xFFFF == 0xFFFF
                                && matches!(a, V::Inst(zi) if matches!(self.insts[zi as usize].op, Op::Cast(Cast::ZExt, u) if self.int_bits(self.type_of(u)) == Some(16))) =>
                        {
                            Some(a)
                        }
                        (Bin::And, Some(m), None)
                            if f16_intrinsic
                                && m & 0xFFFF == 0xFFFF
                                && matches!(b, V::Inst(zi) if matches!(self.insts[zi as usize].op, Op::Cast(Cast::ZExt, u) if self.int_bits(self.type_of(u)) == Some(16))) =>
                        {
                            Some(b)
                        }
                        (Bin::And | Bin::Or, _, _) if a == b => Some(a),
                        (Bin::LShr, None, Some(16)) if f16_intrinsic => {
                            if let Some((_, hi)) = self.split_packed_halves(a)
                                && self.fits_in_u16(hi)
                            {
                                Some(hi)
                            } else if let V::Inst(si) = a
                                && let Op::Bin(Bin::Shl, hi, sh) = self.insts[si as usize].op
                                && self.int_k(sh).is_some_and(|(_, k)| k == 16)
                                && self.fits_in_u16(hi)
                            {
                                Some(hi)
                            } else {
                                None
                            }
                        }
                        (Bin::And, None, Some(0xFFFF)) if f16_intrinsic => {
                            if let Some(lo) = self.strip_high_16_half(a) {
                                if self.fits_in_u16(lo) {
                                    Some(lo)
                                } else {
                                    self.insts[i as usize].op = Op::Bin(Bin::And, lo, b);
                                    *changed = true;
                                    return None;
                                }
                            } else {
                                None
                            }
                        }
                        (Bin::And, Some(0xFFFF), None) if f16_intrinsic => {
                            if let Some(lo) = self.strip_high_16_half(b) {
                                if self.fits_in_u16(lo) {
                                    Some(lo)
                                } else {
                                    self.insts[i as usize].op = Op::Bin(Bin::And, a, lo);
                                    *changed = true;
                                    return None;
                                }
                            } else {
                                None
                            }
                        }
                        _ => None,
                    };
                    if basic.is_some() {
                        return basic;
                    }
                }
                if !fold_ident {
                    return None;
                }
                match (op, ka, kb) {
                    (Bin::Shl | Bin::LShr | Bin::AShr, Some(0), _) => return Some(a),
                    (Bin::Sub | Bin::Xor, _, _) if a == b => return Some(self.k(ty, bits, 0)),
                    _ => {}
                }
                // Wrapping constant reassociation `(x op k1) op k2 -> x op (k1 op k2)`
                // (including commutative left-constant forms) for associative integer ops.
                if matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor) {
                    let (var, k2) = match (ka, kb) {
                        (None, Some(k2)) => (a, k2),
                        (Some(k2), None) => (b, k2),
                        _ => return None,
                    };
                    if let V::Inst(inner) = var
                        && let Op::Bin(op2, x, y) = self.insts[inner as usize].op
                        && op2 == op
                    {
                        let inner_pair = match (self.int_k(x), self.int_k(y)) {
                            (None, Some((_, k1))) => Some((x, k1)),
                            (Some((_, k1)), None) => Some((y, k1)),
                            _ => None,
                        };
                        if let Some((base, k1)) = inner_pair {
                            let combined = (match op {
                                Bin::Add => k1.wrapping_add(k2),
                                Bin::Mul => k1.wrapping_mul(k2),
                                Bin::And => k1 & k2,
                                Bin::Or => k1 | k2,
                                Bin::Xor => k1 ^ k2,
                                _ => unreachable!(),
                            }) & all;
                            match (op, combined) {
                                (Bin::Add | Bin::Or | Bin::Xor, 0) => return Some(base),
                                (Bin::Mul, 1) => return Some(base),
                                (Bin::Mul | Bin::And, 0) => return Some(self.k(ty, bits, 0)),
                                (Bin::And, m) if m == all => return Some(base),
                                (Bin::Or, m) if m == all => return Some(self.k(ty, bits, all)),
                                _ => {}
                            }
                            let kc = self.k(ty, bits, combined);
                            self.insts[i as usize].op = Op::Bin(op, base, kc);
                            *changed = true;
                            return None;
                        }
                    }
                }
                // Collapse chained same-direction shifts `(x sh k1) sh k2` when both shift
                // counts are strictly `< bits` (out-of-range shift counts stay untouched).
                if matches!(op, Bin::Shl | Bin::LShr | Bin::AShr)
                    && let Some(k2) = kb
                    && k2 < u64::from(bits)
                    && let V::Inst(inner) = a
                    && let Op::Bin(op2, base, c1) = self.insts[inner as usize].op
                    && op2 == op
                    && let Some((_, k1)) = self.int_k(c1)
                    && k1 < u64::from(bits)
                {
                    let total = k1 + k2;
                    if total == 0 {
                        return Some(base);
                    } else if total < u64::from(bits) {
                        let kt = self.k(ty, bits, total);
                        self.insts[i as usize].op = Op::Bin(op, base, kt);
                        *changed = true;
                        return None;
                    } else if matches!(op, Bin::Shl | Bin::LShr) {
                        return Some(self.k(ty, bits, 0));
                    }
                }
                None
            }
            Op::Cmp(p, a, b) if p <= pred::TRUE => {
                if !fold {
                    return None;
                }
                // Two float constants compare one way (`v_mul_legacy` asks
                // whether its constant factor is zero).
                let (V::Const(x), V::Const(y)) = (a, b) else {
                    return None;
                };
                let (Const::Float(x), Const::Float(y)) =
                    (&self.consts[x as usize].1, &self.consts[y as usize].1)
                else {
                    return None;
                };
                let (x, y) = (f32::from_bits(*x), f32::from_bits(*y));
                let unordered = x.is_nan() || y.is_nan();
                // Bits 0-2 of a predicate: equal, greater, less; bit 3:
                // or unordered.
                let holds = if unordered {
                    p & 8 != 0
                } else {
                    (p & 1 != 0 && x == y) || (p & 2 != 0 && x > y) || (p & 4 != 0 && x < y)
                };
                Some(self.bool(holds))
            }
            Op::Cmp(p, a, b) => {
                if !(pred::EQ..=pred::SLE).contains(&p) {
                    return None;
                }
                if fold {
                    let holds = |x: u64, y: u64, bits: u32| {
                        let (sx, sy) = (signed(bits, x), signed(bits, y));
                        match p {
                            pred::EQ => x == y,
                            pred::NE => x != y,
                            pred::IUGT => x > y,
                            pred::IUGE => x >= y,
                            pred::IULT => x < y,
                            pred::IULE => x <= y,
                            pred::SGT => sx > sy,
                            pred::SGE => sx >= sy,
                            pred::SLT => sx < sy,
                            _ => sx <= sy,
                        }
                    };
                    if let (Some((bits, x)), Some((_, y))) = (self.int_k(a), self.int_k(b)) {
                        return Some(self.bool(holds(x, y, bits)));
                    }
                    if a == b {
                        return Some(self.bool(holds(0, 0, 32)));
                    }
                    // A bit widened and tested again is the bit.
                    if p == pred::NE
                        && self.int_k(b).is_some_and(|k| k.1 == 0)
                        && let V::Inst(z) = a
                        && let Op::Cast(Cast::ZExt, x) = self.insts[z as usize].op
                        && self.type_of(x) == ty
                    {
                        return Some(x);
                    }
                }
                if fold_ident && matches!(p, pred::EQ | pred::NE) {
                    let cndmask_cond = |sel: V, zero: V| -> Option<V> {
                        if !self.int_k(zero).is_some_and(|k| k.1 == 0) {
                            return None;
                        }
                        let V::Inst(z) = sel else { return None };
                        let Op::Select(c, t, f) = self.insts[z as usize].op else {
                            return None;
                        };
                        if self.type_of(c) != ty {
                            return None;
                        }
                        let (_, kt) = self.int_k(t)?;
                        let (_, kf) = self.int_k(f)?;
                        if p == pred::NE && kt != 0 && kf == 0 {
                            Some(c)
                        } else if p == pred::EQ && kt == 0 && kf != 0 {
                            Some(c)
                        } else {
                            None
                        }
                    };
                    if let Some(c) = cndmask_cond(a, b).or_else(|| cndmask_cond(b, a)) {
                        return Some(c);
                    }
                }
                if pr3510 && matches!(p, pred::EQ | pred::NE) {
                    let fold_sel = |sel_v: V, k_v: V| -> Option<(bool, bool, V)> {
                        let V::Inst(si) = sel_v else { return None };
                        let Op::Select(c, t, f) = self.insts[si as usize].op else {
                            return None;
                        };
                        let (_, k1) = self.int_k(t)?;
                        let (_, k2) = self.int_k(f)?;
                        let (_, k3) = self.int_k(k_v)?;
                        let th = if p == pred::EQ { k1 == k3 } else { k1 != k3 };
                        let fh = if p == pred::EQ { k2 == k3 } else { k2 != k3 };
                        Some((th, fh, c))
                    };
                    if let Some((th, fh, c)) = fold_sel(a, b).or_else(|| fold_sel(b, a)) {
                        match (th, fh) {
                            (true, true) => return Some(self.bool(true)),
                            (false, false) => return Some(self.bool(false)),
                            (true, false) => return Some(c),
                            (false, true) => {
                                let t = self.bool(true);
                                self.insts[i as usize].op = Op::Bin(Bin::Xor, c, t);
                                *changed = true;
                                return None;
                            }
                        }
                    }
                }
                None
            }
            Op::Select(mut c, mut t, mut f) => {
                if fold && let Some((_, c)) = self.int_k(c) {
                    return Some(if c != 0 { t } else { f });
                }
                if pr3510
                    && self.int_bits(ty) == Some(1)
                    && self.int_k(t).is_some_and(|k| k.1 == 1)
                    && self.int_k(f).is_some_and(|k| k.1 == 0)
                {
                    return Some(c);
                }
                let mut inner = false;
                // `select (c ^ 1), t, f` -> `select c, f, t` (eliminates the xor and
                // exposes nested selects on `c`).
                if (fold_ident || pr3510)
                    && let V::Inst(cx) = c
                    && let Op::Bin(Bin::Xor, x, y) = self.insts[cx as usize].op
                {
                    let inv = if self.int_k(y) == Some((1, 1)) {
                        Some(x)
                    } else if self.int_k(x) == Some((1, 1)) {
                        Some(y)
                    } else {
                        None
                    };
                    if let Some(c0) = inv {
                        (c, t, f) = (c0, f, t);
                        inner = true;
                    }
                }
                if fold {
                    // Under the same condition an inner select is one of its
                    // operands (two guarded writes of one register in a row).
                    while let V::Inst(x) = t
                        && let Op::Select(c2, t2, _) = self.insts[x as usize].op
                        && c2 == c
                    {
                        (t, inner) = (t2, true);
                    }
                    while let V::Inst(x) = f
                        && let Op::Select(c2, _, f2) = self.insts[x as usize].op
                        && c2 == c
                    {
                        (f, inner) = (f2, true);
                    }
                    if t == f {
                        return Some(t);
                    }
                    if self.int_bits(ty) == Some(1)
                        && self.int_k(t).is_some_and(|k| k.1 == 1)
                        && self.int_k(f).is_some_and(|k| k.1 == 0)
                    {
                        return Some(c);
                    }
                }
                if inner {
                    self.insts[i as usize].op = Op::Select(c, t, f);
                    *changed = true;
                }
                None
            }
            Op::Cast(op, x) if fold => {
                let from = self.type_of(x);
                let through = match x {
                    V::Inst(y) => match self.insts[y as usize].op {
                        Op::Cast(op2, z) => Some((op2, z)),
                        _ => None,
                    },
                    _ => None,
                };
                match op {
                    Cast::Bitcast => {
                        if from == ty {
                            return Some(x);
                        }
                        // There and back: the bits are the same.
                        if let Some((Cast::Bitcast, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        if crate::emit::w10_pr3883_enabled() || pr3510 {
                            let is_i32_f32_pair = (self.int_bits(from) == Some(32)
                                && self.types[ty.0 as usize] == TypeDef::Float)
                                || (self.types[from.0 as usize] == TypeDef::Float
                                    && self.int_bits(ty) == Some(32));
                            if is_i32_f32_pair
                                && let V::Inst(s) = x
                                && let Op::Select(c, a, b) = self.insts[s as usize].op
                                && self.can_free_bitcast(a, from, ty)
                                && self.can_free_bitcast(b, from, ty)
                            {
                                let a2 = self.free_bitcast(a, from, ty).expect("pre-checked a");
                                let b2 = self.free_bitcast(b, from, ty).expect("pre-checked b");
                                if a2 == b2 {
                                    return Some(a2);
                                }
                                self.insts[i as usize].op = Op::Select(c, a2, b2);
                                *changed = true;
                                return None;
                            }
                            return self.const_bitcast(x, from, ty);
                        }
                        let V::Const(c) = x else { return None };
                        let to_float = matches!(self.types[ty.0 as usize], TypeDef::Float);
                        let to_half = matches!(self.types[ty.0 as usize], TypeDef::Half);
                        match self.consts[c as usize].1 {
                            Const::Int(bits) if to_float && self.int_bits(from) == Some(32) => {
                                Some(self.f32(bits as u32))
                            }
                            Const::Int(bits) if to_half && self.int_bits(from) == Some(16) => {
                                Some(self.f16(bits as u16))
                            }
                            Const::Float(bits) if self.int_bits(ty) == Some(32) => {
                                Some(self.int_const(ty, i64::from(bits as i32)))
                            }
                            Const::Half(bits) if self.int_bits(ty) == Some(16) => {
                                Some(self.int_const(ty, i64::from(bits as i16)))
                            }
                            _ => None,
                        }
                    }
                    Cast::ZExt | Cast::SExt | Cast::Trunc => {
                        let to = self.int_bits(ty)?;
                        if let Some((bits, k)) = self.int_k(x) {
                            let k = if op == Cast::SExt {
                                signed(bits, k) as u64
                            } else {
                                k
                            };
                            return Some(self.k(ty, to, k));
                        }
                        // Widened and narrowed again.
                        if op == Cast::Trunc
                            && let Some((Cast::ZExt | Cast::SExt, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        if f16_intrinsic
                            && op == Cast::Trunc
                            && to == 16
                            && let V::Inst(oi) = x
                            && let Op::Bin(Bin::Or | Bin::Xor | Bin::Add, lo, hi) = self.insts[oi as usize].op
                        {
                            if let V::Inst(si) = hi
                                && let Op::Bin(Bin::Shl, _, sh) = self.insts[si as usize].op
                                && self.int_k(sh).is_some_and(|(_, k)| k >= 16)
                            {
                                self.insts[i as usize].op = Op::Cast(Cast::Trunc, lo);
                                *changed = true;
                                return None;
                            }
                            if let V::Inst(si) = lo
                                && let Op::Bin(Bin::Shl, _, sh) = self.insts[si as usize].op
                                && self.int_k(sh).is_some_and(|(_, k)| k >= 16)
                            {
                                self.insts[i as usize].op = Op::Cast(Cast::Trunc, hi);
                                *changed = true;
                                return None;
                            }
                        }
                        if f16_intrinsic
                            && op == Cast::Trunc
                            && to == 16
                            && let Some(lo) = self.strip_high_16_half(x)
                        {
                            self.insts[i as usize].op = Op::Cast(Cast::Trunc, lo);
                            *changed = true;
                            return None;
                        }
                        if f16_intrinsic
                            && op == Cast::Trunc
                            && to == 16
                            && let V::Inst(ri) = x
                            && let Op::Bin(Bin::LShr, src, sh) = self.insts[ri as usize].op
                            && self.int_k(sh).is_some_and(|(_, k)| k == 16)
                        {
                            if let Some((_, hi)) = self.split_packed_halves(src) {
                                self.insts[i as usize].op = Op::Cast(Cast::Trunc, hi);
                                *changed = true;
                                return None;
                            }
                            if let V::Inst(si) = src
                                && let Op::Bin(Bin::Shl, hi, sh2) = self.insts[si as usize].op
                                && self.int_k(sh2).is_some_and(|(_, k)| k == 16)
                            {
                                self.insts[i as usize].op = Op::Cast(Cast::Trunc, hi);
                                *changed = true;
                                return None;
                            }
                        }
                        None
                    }
                    Cast::FpTrunc if f16_intrinsic && matches!(self.types[ty.0 as usize], TypeDef::Half) => {
                        if let Some((Cast::FpExt, h)) = through
                            && self.type_of(h) == ty
                            && self.is_quiet_half(h)
                        {
                            return Some(h);
                        }
                        if let V::Const(c) = x
                            && let Const::Float(bits) = self.consts[c as usize].1
                        {
                            return Some(self.f16(crate::emit::lower::half_bits(bits, false) as u16));
                        }
                        None
                    }
                    _ => None,
                }
            }
            Op::Call(func, args)
                if fold
                    && self.funcs[func as usize].name == "dx.op.legacyF16ToF32"
                    && args.len() == 2 =>
            {
                if f16_intrinsic && let Some(h) = self.unwrap_low_half(args[1]) {
                    self.insts[i as usize].op = Op::Cast(Cast::FpExt, h);
                    *changed = true;
                    return None;
                }
                // #2750: the conversion reads only the low 16 bits.
                if let V::Inst(input) = args[1]
                    && let Op::Bin(Bin::And, a, b) = self.insts[input as usize].op
                {
                    let keeps_half = |v| self.int_k(v).is_some_and(|(_, mask)| mask & 0xffff == 0xffff);
                    let raw = if keeps_half(b) {
                        Some(a)
                    } else if keeps_half(a) {
                        Some(b)
                    } else {
                        None
                    };
                    if let Some(raw) = raw {
                        let Op::Call(_, args) = &mut self.insts[i as usize].op else { unreachable!() };
                        args[1] = raw;
                        *changed = true;
                    }
                }
                None
            }
            Op::Call(f, args) if pr3510 => {
                let name = self.funcs[f as usize].name.as_str();
                if name == "dx.op.binary.i32" && args.len() == 3 {
                    let opcode = self.int_k(args[0])?.1;
                    let (a, b) = (args[1], args[2]);
                    if !matches!(opcode, 37..=40) {
                        return None;
                    }
                    if a == b {
                        return Some(a);
                    }
                    if let (Some((32, x)), Some((32, y))) = (self.int_k(a), self.int_k(b)) {
                        let (xu, yu) = (x as u32, y as u32);
                        let r = match opcode {
                            37 => (xu as i32).max(yu as i32) as u32,
                            38 => (xu as i32).min(yu as i32) as u32,
                            39 => xu.max(yu),
                            40 => xu.min(yu),
                            _ => unreachable!(),
                        };
                        return Some(self.i32(r));
                    }
                    if opcode == 40 {
                        if let Some((32, k)) = self.int_k(b) {
                            if k == 0 {
                                return Some(b);
                            }
                            if self.int_info(infos, a).max <= k as u32 {
                                return Some(a);
                            }
                        }
                        if let Some((32, k)) = self.int_k(a) {
                            if k == 0 {
                                return Some(a);
                            }
                            if self.int_info(infos, b).max <= k as u32 {
                                return Some(b);
                            }
                        }
                    } else if opcode == 39 {
                        if let Some((32, k)) = self.int_k(b) {
                            if k == 0 {
                                return Some(a);
                            }
                            if k as u32 == u32::MAX {
                                return Some(b);
                            }
                        }
                        if let Some((32, k)) = self.int_k(a) {
                            if k == 0 {
                                return Some(b);
                            }
                            if k as u32 == u32::MAX {
                                return Some(a);
                            }
                        }
                    }
                    return None;
                }
                if name == "dx.op.unaryBits.i32" && args.len() == 2 {
                    let opcode = self.int_k(args[0])?.1;
                    let (32, x) = self.int_k(args[1])? else {
                        return None;
                    };
                    let xu = x as u32;
                    let r = match opcode {
                        31 => xu.count_ones(),
                        32 => {
                            if xu == 0 {
                                u32::MAX
                            } else {
                                xu.trailing_zeros()
                            }
                        }
                        33 => {
                            if xu == 0 {
                                u32::MAX
                            } else {
                                xu.leading_zeros()
                            }
                        }
                        34 => {
                            if xu == 0 || xu == u32::MAX {
                                u32::MAX
                            } else {
                                let m = if (xu as i32) < 0 { !xu } else { xu };
                                m.leading_zeros()
                            }
                        }
                        _ => return None,
                    };
                    return Some(self.i32(r));
                }
                None
            }
            Op::Load(ptr) if pr3510 => {
                let V::Inst(g) = ptr else { return None };
                let Op::Gep(_, V::Global(gid), idxs) = &self.insts[g as usize].op else {
                    return None;
                };
                if idxs.len() != 2 || self.int_k(idxs[0]).is_none_or(|k| k.1 != 0) {
                    return None;
                }
                let (_, idx) = self.int_k(idxs[1])?;
                let init = self.globals[*gid as usize].init?;
                let Const::Aggregate(elems) = &self.consts[init as usize].1 else {
                    return None;
                };
                let elem = *elems.get(usize::try_from(idx).ok()?)?;
                (self.consts[elem as usize].0 == ty).then_some(V::Const(elem))
            }
            _ => None,
        }
    }

    /// [`BITS`]: what is known of the 32-bit integer `v`, looking `depth`
    /// instructions up from it. `minimum`: the function of [`UMIN`].
    fn known(&self, v: V, minimum: u32, depth: u32) -> Known {
        if let Some((32, k)) = self.int_k(v) {
            return Known::of(k as u32);
        }
        let V::Inst(i) = v else { return Known::NOTHING };
        if depth == 0 || self.int_bits(self.insts[i as usize].ty) != Some(32) {
            return Known::NOTHING;
        }
        let of = |v: V| self.known(v, minimum, depth - 1);
        let amount = |v: V| self.int_k(v).map(|k| k.1).filter(|&k| k < 32).map(|k| k as u32);
        match &self.insts[i as usize].op {
            Op::Bin(Bin::And, a, b) => {
                let (a, b) = (of(*a), of(*b));
                Known { zeros: a.zeros | b.zeros, ones: a.ones & b.ones, most: a.most.min(b.most) }.tightened()
            }
            Op::Bin(Bin::Or, a, b) => {
                let (a, b) = (of(*a), of(*b));
                Known { zeros: a.zeros & b.zeros, ones: a.ones | b.ones, most: u32::MAX }.tightened()
            }
            Op::Bin(Bin::Add, a, b) => {
                let (a, b) = (of(*a), of(*b));
                Known { zeros: 0, ones: 0, most: a.most.saturating_add(b.most) }.tightened()
            }
            Op::Bin(Bin::Shl, a, k) => {
                let Some(k) = amount(*k) else { return Known::NOTHING };
                let a = of(*a);
                let most = if a.most.leading_zeros() >= k { a.most << k } else { u32::MAX };
                Known { zeros: a.zeros << k | !(u32::MAX << k), ones: a.ones << k, most }.tightened()
            }
            Op::Bin(Bin::LShr, a, k) => {
                let Some(k) = amount(*k) else { return Known::NOTHING };
                let a = of(*a);
                Known { zeros: a.zeros >> k | !(u32::MAX >> k), ones: a.ones >> k, most: a.most >> k }.tightened()
            }
            Op::Select(_, t, f) => {
                let (t, f) = (of(*t), of(*f));
                Known { zeros: t.zeros & f.zeros, ones: t.ones & f.ones, most: t.most.max(f.most) }.tightened()
            }
            Op::Call(f, args) if *f == minimum && args.len() == 3 && self.int_k(args[0]).is_some_and(|k| k.1 == UMIN) => {
                let (a, b) = (of(args[1]), of(args[2]));
                Known { zeros: a.zeros & b.zeros, ones: a.ones & b.ones, most: a.most.min(b.most) }.tightened()
            }
            _ => Known::NOTHING,
        }
    }

    /// [`BITS`]: the value instruction `i` is known to have without it, if
    /// any; or gives `i` a simpler form (`changed` says so). `minimum`: the
    /// function of [`UMIN`].
    fn decided(&mut self, i: u32, minimum: u32, changed: &mut bool) -> Option<V> {
        const DEPTH: u32 = 6;
        if let Op::Call(f, args) = &self.insts[i as usize].op {
            if *f != minimum || args.len() != 3 || self.int_k(args[0]).is_none_or(|k| k.1 != UMIN) {
                return None;
            }
            let (x, y) = (args[1], args[2]);
            let (a, b) = (self.known(x, minimum, DEPTH), self.known(y, minimum, DEPTH));
            return if a.most <= b.ones {
                Some(x)
            } else if b.most <= a.ones {
                Some(y)
            } else {
                None
            };
        }
        let Op::Cmp(p, x, y) = self.insts[i as usize].op else {
            return None;
        };
        if !(pred::EQ..=pred::SLE).contains(&p) || self.int_bits(self.type_of(x)) != Some(32) {
            return None;
        }
        if matches!(p, pred::EQ | pred::NE)
            && self.int_k(y).is_some_and(|k| k.1 == 0)
            && let V::Inst(z) = x
            && let Op::Bin(Bin::LShr, value, by) = self.insts[z as usize].op
            && self.int_k(by).is_some_and(|k| k.1 == 31)
        {
            let sign = if p == pred::NE { pred::SLT } else { pred::SGE };
            self.insts[i as usize].op = Op::Cmp(sign, value, y);
            *changed = true;
            return None;
        }
        let (a, b) = (self.known(x, minimum, DEPTH), self.known(y, minimum, DEPTH));
        let differ = a.ones & b.zeros != 0 || a.zeros & b.ones != 0;
        let holds = match p {
            pred::EQ if differ => false,
            pred::NE if differ => true,
            pred::IULT if a.most < b.ones => true,
            pred::IULT if a.ones >= b.most => false,
            pred::IULE if a.most <= b.ones => true,
            pred::IULE if a.ones > b.most => false,
            pred::IUGT if a.ones > b.most => true,
            pred::IUGT if a.most <= b.ones => false,
            pred::IUGE if a.ones >= b.most => true,
            pred::IUGE if a.most < b.ones => false,
            _ => return None,
        };
        Some(self.bool(holds))
    }

    /// Whether a `dx.op.*` name and arguments represent a pure value-only math
    /// intrinsic safe to execute speculatively (never accesses descriptors,
    /// resources, inputs, memory, or neighbor quad lanes, and never traps on
    /// any bit pattern).
    pub(super) fn is_speculatable_pure_call(&self, name: &str, args: &[V]) -> bool {
        let base = name.split('.').next().unwrap_or(name);
        if base == "unary" {
            // Allow only pure per-lane math opcodes (6..=30); screen
            // derivatives (`DerivCoarseX/Y` = 83..=84, `DerivFineX/Y` = 85..=86)
            // read neighbor quad lanes and must not unwrap guarded operands.
            let Some(&V::Const(c)) = args.first() else {
                return false;
            };
            return matches!(
                self.consts.get(c as usize),
                Some((_, Const::Int(op))) if (6..=30).contains(op)
            );
        }
        matches!(
            base,
            "unaryBits"
                | "binary"
                | "tertiary"
                | "quaternary"
                | "isSpecialFloat"
                | "legacyF16ToF32"
                | "legacyF32ToF16"
                | "bitcastI16toF16"
                | "bitcastF16toI16"
                | "makeDouble"
                | "splitDouble"
                | "dot2AddHalf"
                | "dot2"
                | "dot3"
                | "dot4"
        )
    }

    /// What kind of instruction `i` is for merging.
    fn class(&self, effects: &[Effect], i: u32) -> Effect {
        match &self.insts[i as usize].op {
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => Effect::Pure,
            Op::Load(p) => {
                // A constant table reads the same whatever is stored.
                let base = match *p {
                    V::Inst(g) => match &self.insts[g as usize].op {
                        Op::Gep(_, base, _) => *base,
                        _ => *p,
                    },
                    _ => *p,
                };
                match base {
                    V::Global(g) if self.globals[g as usize].init.is_some() => Effect::Pure,
                    _ => Effect::Reads,
                }
            }
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => Effect::Writes,
            Op::Phi(_) => Effect::Lanes,
            Op::Call(f, _) => effects[*f as usize],
        }
    }

    /// Whether the program holds a store to a buffer or an atomic (texture
    /// stores change no buffer).
    pub(super) fn stores_to_buffers(&self) -> bool {
        let is_store: Vec<bool> = self
            .funcs
            .iter()
            .map(|f| {
                let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
                name.starts_with("bufferStore")
                    || name.starts_with("rawBufferStore")
                    || name.starts_with("atomic")
            })
            .collect();
        if !is_store.iter().any(|&s| s) {
            return false;
        }
        self.blocks.iter().flat_map(|blk| &blk.body).any(|&i| {
            matches!(self.insts[i as usize].op, Op::Call(f, _) if is_store[f as usize])
        })
    }

    fn fixed_funcs(&self) -> FixedFuncs {
        let mut buf_load = Vec::with_capacity(self.funcs.len());
        let mut annotate = None;
        let mut binding = None;
        for (idx, f) in self.funcs.iter().enumerate() {
            let name = f.name.as_str();
            let short = name.strip_prefix("dx.op.").unwrap_or(name);
            buf_load.push(short.starts_with("rawBufferLoad") || short.starts_with("bufferLoad"));
            if name == "dx.op.annotateHandle" {
                annotate = Some(idx as u32);
            } else if name == "dx.op.createHandleFromBinding" {
                binding = Some(idx as u32);
            }
        }
        FixedFuncs { buf_load, annotate, binding }
    }

    /// Root binding slot in [`ROOT_CBV_SPACE`] for a class-0 SRV handle `h`, if statically known.
    fn root_srv_binding_slot(&self, h: V) -> Option<u32> {
        let call = |v: V, name: &str| -> Option<&[V]> {
            let V::Inst(a) = v else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            (self.funcs[*f as usize].name == name).then_some(&args[..])
        };
        let annotated = call(h, "dx.op.annotateHandle")?;
        let made = call(*annotated.get(1)?, "dx.op.createHandleFromBinding")?;
        let V::Const(bind) = *made.get(1)? else {
            return None;
        };
        let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
            return None;
        };
        let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
            Const::Int(x) => Some(x as u64 & 0xffff_ffff),
            _ => None,
        };
        if field(2)? == u64::from(ROOT_CBV_SPACE) && field(3)? == 0 {
            u32::try_from(field(0)?).ok()
        } else {
            None
        }
    }

    /// True if `v` is an element loaded from the host's `SLOT_SHIFTS` root SRV table
    /// (always in `{0, 4, 8, 12}`).
    fn is_slot_shifts_val(&self, v: V) -> bool {
        let V::Inst(i) = v else { return false };
        let extract = match self.insts[i as usize].op {
            Op::Cast(Cast::Bitcast, V::Inst(ex)) => ex,
            Op::Extract(..) => i,
            _ => return false,
        };
        let Op::Extract(V::Inst(ld), ch) = self.insts[extract as usize].op else {
            return false;
        };
        if ch > 3 {
            return false;
        }
        let Op::Call(f, args) = &self.insts[ld as usize].op else {
            return false;
        };
        let fname = self.funcs[*f as usize].name.as_str();
        if fname != "dx.op.rawBufferLoad.f32" && fname != "dx.op.rawBufferLoad.i32" {
            return false;
        }
        args.get(1).and_then(|&h| self.root_srv_binding_slot(h)) == Some(u32::from(SLOT_SHIFTS))
    }

    fn int_info(&self, infos: &[IntInfo], v: V) -> IntInfo {
        match v {
            V::Const(_) => match self.int_k(v) {
                Some((bits, k)) if bits <= 32 => IntInfo::exact(k as u32),
                _ => IntInfo::UNKNOWN,
            },
            V::Inst(i) => infos.get(i as usize).copied().unwrap_or(IntInfo::UNKNOWN),
            _ => IntInfo::UNKNOWN,
        }
    }

    fn compute_int_info(&self, infos: &[IntInfo], i: u32) -> IntInfo {
        let inst = &self.insts[i as usize];
        if self.int_bits(inst.ty) != Some(32) {
            return IntInfo::UNKNOWN;
        }
        if self.is_slot_shifts_val(V::Inst(i)) {
            return IntInfo {
                zeros: !0xCu32,
                max: 12,
            }
            .normalized();
        }
        match &inst.op {
            Op::Bin(op, a, b) => {
                let ia = self.int_info(infos, *a);
                let ib = self.int_info(infos, *b);
                match op {
                    Bin::And => IntInfo {
                        zeros: ia.zeros | ib.zeros,
                        max: ia.max.min(ib.max),
                    },
                    Bin::Or | Bin::Xor => IntInfo {
                        zeros: ia.zeros & ib.zeros,
                        max: ia.max.saturating_add(ib.max),
                    },
                    Bin::LShr => {
                        let Some((32, s)) = self.int_k(*b) else {
                            return IntInfo::UNKNOWN;
                        };
                        let Ok(s) = u32::try_from(s) else {
                            return IntInfo::UNKNOWN;
                        };
                        if s >= 32 {
                            return IntInfo::UNKNOWN;
                        }
                        let hi = if s == 0 { 0 } else { !0u32 << (32 - s) };
                        IntInfo {
                            zeros: (ia.zeros >> s) | hi,
                            max: ia.max >> s,
                        }
                    }
                    Bin::Shl => {
                        let Some((32, s)) = self.int_k(*b) else {
                            return IntInfo::UNKNOWN;
                        };
                        let Ok(s) = u32::try_from(s) else {
                            return IntInfo::UNKNOWN;
                        };
                        if s >= 32 {
                            return IntInfo::UNKNOWN;
                        }
                        let lo = if s == 0 { 0 } else { (1u32 << s) - 1 };
                        IntInfo {
                            zeros: (ia.zeros << s) | lo,
                            max: u32::try_from(u64::from(ia.max) << s).unwrap_or(u32::MAX),
                        }
                    }
                    Bin::Add => {
                        let tz = ia.zeros.trailing_ones().min(ib.zeros.trailing_ones());
                        let lo = if tz >= 32 { u32::MAX } else { (1u32 << tz) - 1 };
                        IntInfo {
                            zeros: lo,
                            max: ia.max.saturating_add(ib.max),
                        }
                    }
                    Bin::Mul => {
                        let tz = ia
                            .zeros
                            .trailing_ones()
                            .saturating_add(ib.zeros.trailing_ones())
                            .min(32);
                        let lo = if tz >= 32 { u32::MAX } else { (1u32 << tz) - 1 };
                        IntInfo {
                            zeros: lo,
                            max: ia.max.saturating_mul(ib.max),
                        }
                    }
                    Bin::UDiv => {
                        let Some((32, d)) = self.int_k(*b) else {
                            return IntInfo::UNKNOWN;
                        };
                        let d = d as u32;
                        if d == 0 {
                            return IntInfo::UNKNOWN;
                        }
                        IntInfo {
                            zeros: 0,
                            max: ia.max / d,
                        }
                    }
                    Bin::URem => {
                        let Some((32, d)) = self.int_k(*b) else {
                            return IntInfo::UNKNOWN;
                        };
                        let d = d as u32;
                        if d == 0 {
                            return IntInfo::UNKNOWN;
                        }
                        IntInfo {
                            zeros: 0,
                            max: ia.max.min(d - 1),
                        }
                    }
                    _ => IntInfo::UNKNOWN,
                }
                .normalized()
            }
            Op::Cast(Cast::ZExt, x) => {
                if let Some(from_bits) = self.int_bits(self.type_of(*x))
                    && from_bits < 32
                {
                    let m = (1u32 << from_bits) - 1;
                    IntInfo { zeros: !m, max: m }.normalized()
                } else {
                    IntInfo::UNKNOWN
                }
            }
            Op::Select(_, t, f) => {
                IntInfo::join(self.int_info(infos, *t), self.int_info(infos, *f)).normalized()
            }
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                if name == "dx.op.binary.i32" && args.len() == 3 {
                    let Some((_, op)) = self.int_k(args[0]) else {
                        return IntInfo::UNKNOWN;
                    };
                    let ia = self.int_info(infos, args[1]);
                    let ib = self.int_info(infos, args[2]);
                    match op {
                        40 => IntInfo {
                            zeros: ia.zeros & ib.zeros,
                            max: ia.max.min(ib.max),
                        }
                        .normalized(),
                        39 => IntInfo {
                            zeros: ia.zeros & ib.zeros,
                            max: ia.max.max(ib.max),
                        }
                        .normalized(),
                        _ => IntInfo::UNKNOWN,
                    }
                } else if name == "dx.op.unaryBits.i32" && args.len() == 2 {
                    if self.int_k(args[0]).is_some_and(|k| k.1 == 31) {
                        IntInfo {
                            zeros: !63u32,
                            max: 32,
                        }
                        .normalized()
                    } else {
                        IntInfo::UNKNOWN
                    }
                } else {
                    IntInfo::UNKNOWN
                }
            }
            _ => IntInfo::UNKNOWN,
        }
    }

    fn write_domain(&self, i: u32) -> WriteDomain {
        match &self.insts[i as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => WriteDomain::Lds,
            Op::Call(f, _) => {
                let name = self.funcs[*f as usize].name.as_str();
                let name = name.strip_prefix("dx.op.").unwrap_or(name);
                if name.starts_with("storeOutput")
                    || name.starts_with("storeVertexOutput")
                    || name.starts_with("storePrimitiveOutput")
                    || name.starts_with("emitIndices")
                    || name.starts_with("setMeshOutputCounts")
                    || name.starts_with("emitStream")
                    || name.starts_with("cutStream")
                    || name.starts_with("emitThenCutStream")
                    || name.starts_with("storePatchConstant")
                {
                    WriteDomain::None
                } else if name == "discard" {
                    WriteDomain::Lanes
                } else if name.starts_with("rawBufferStore")
                    || name.starts_with("bufferStore")
                    || name.starts_with("textureStore")
                    || name.starts_with("atomicBinOp")
                    || name.starts_with("atomicCompareExchange")
                {
                    WriteDomain::Res
                } else if name == "barrier" {
                    WriteDomain::LdsAndRes
                } else {
                    WriteDomain::All
                }
            }
            _ => WriteDomain::None,
        }
    }

    /// [`FIXED`]: whether `i` reads a buffer the program cannot change:
    /// any buffer read where the program stores to none (`every`), else a
    /// read of one of the host's own tables, which no view of the title's
    /// lies in.
    fn fixed_read(&self, i: u32, every: bool, ff: &FixedFuncs) -> bool {
        let call = |v: V, expected_fn: Option<u32>| -> Option<&[V]> {
            let target = expected_fn?;
            let V::Inst(a) = v else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            (*f == target).then_some(&args[..])
        };
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return false;
        };
        if !ff.buf_load[*f as usize] {
            return false;
        }
        if every {
            return true;
        }
        // The handle's binding: (first, last, space, class), class 0 an SRV.
        let binding = || -> Option<bool> {
            let annotated = call(*args.get(1)?, ff.annotate)?;
            let made = call(*annotated.get(1)?, ff.binding)?;
            let V::Const(bind) = *made.get(1)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
                return None;
            };
            let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
                Const::Int(x) => Some(x as u64 & 0xffff_ffff),
                _ => None,
            };
            let tables = [SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES].map(u64::from);
            Some(tables.contains(&field(0)?) && field(2)? == u64::from(ROOT_CBV_SPACE) && field(3)? == 0)
        };
        binding().unwrap_or(false)
    }

    /// [`FOLD`], [`REUSE`], [`FACTS`], [`LOADS`] and [`FIXED`]: one walk over the
    /// dominator tree. Returns whether anything changed.
    pub(super) fn merge(&mut self, passes: u32) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let effects = self.effects();
        let tree = self.dominator_tree();
        let fold = passes & FOLD != 0;
        let fold_ident = passes & FOLD_IDENT != 0;
        let pr3510 = crate::emit::w10_pr3510_enabled();
        let fixed = (passes & FIXED != 0).then(|| (!self.stores_to_buffers(), self.fixed_funcs()));
        let minimum = (passes & BITS != 0)
            .then(|| self.funcs.iter().position(|f| f.name == "dx.op.binary.i32").map_or(u32::MAX, |f| f as u32));
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut infos = if pr3510 {
            vec![IntInfo::UNKNOWN; self.insts.len()]
        } else {
            Vec::new()
        };
        let mut changed = false;
        // Joins of one value: until none is left (one gone can leave
        // another with one value).
        if passes & FOLD != 0 {
            let mut again = true;
            while again {
                again = false;
                for &b in &tree.order {
                    for &p in &self.blocks[b].phis {
                        if repl[p as usize].is_some() {
                            continue;
                        }
                        let Op::Phi(incoming) = &self.insts[p as usize].op else {
                            continue;
                        };
                        let mut one = None;
                        let mut same = true;
                        for &(v, _) in incoming {
                            let v = resolve(&repl, v);
                            if v == V::Inst(p) {
                                continue;
                            }
                            match one {
                                None => one = Some(v),
                                Some(o) if o == v => {}
                                Some(_) => same = false,
                            }
                        }
                        if let (true, Some(v)) = (same, one) {
                            repl[p as usize] = Some(v);
                            again = true;
                            changed = true;
                        }
                    }
                }
            }
        }
        // The values every path to the block being walked has computed
        // (those of the blocks above it in the tree, and its own so far).
        let mut known = InstSet::default();
        let mut known_undo: Vec<(u64, u32)> = Vec::new();
        // The reads of the block being walked since its last store in that domain.
        let mut res_read = InstSet::default();
        let mut lds_read = InstSet::default();
        let mut lane_read = InstSet::default();
        let mut lds_forwarded: FxHashMap<V, V> = FxHashMap::default();
        let mut facts = Facts::new(self.insts.len());
        let mut joins: FxHashMap<Vec<(usize, V)>, V> = FxHashMap::default();
        let (yes, no) = (self.bool(true), self.bool(false));
        enum Step {
            Enter(usize),
            Leave(usize, usize, usize),
        }
        let mut steps = vec![Step::Enter(0)];
        while let Some(step) = steps.pop() {
            let b = match step {
                Step::Enter(b) => b,
                Step::Leave(known_mark, bits_mark, cmp_mark) => {
                    for (hash, idx) in known_undo.drain(known_mark..) {
                        known.remove(hash, idx);
                    }
                    for idx in facts.bits_undo.drain(bits_mark..) {
                        facts.bits[idx as usize] = 0;
                    }
                    for k in facts.compares_undo.drain(cmp_mark..) {
                        facts.compares.remove(&k);
                    }
                    continue;
                }
            };
            let known_mark = known_undo.len();
            let bits_mark = facts.bits_undo.len();
            let cmp_mark = facts.compares_undo.len();
            // Reached from one block alone, by one side of its branch: the
            // condition is that side's, here and in every block below.
            if passes & FACTS != 0
                && let [p] = tree.preds[b][..]
                && let Some(Term::CondBr(c, t, f)) = self.blocks[p].term
                && t != f
            {
                self.learn(resolve(&repl, c), b == t, &mut facts, 8);
            }
            let has_bits = !facts.bits_undo.is_empty();
            let known_bit = |facts_bits: &[u8], v: V| match v {
                V::Inst(idx) => match facts_bits[idx as usize] {
                    2 => yes,
                    1 => no,
                    _ => v,
                },
                _ => v,
            };
            res_read.clear();
            if pr3510 {
                lds_read.clear();
                lane_read.clear();
                lds_forwarded.clear();
            }
            // Two joins of the same values from the same blocks are one.
            if passes & REUSE != 0 && self.blocks[b].phis.len() > 1 {
                joins.clear();
                for &p in &self.blocks[b].phis {
                    if repl[p as usize].is_some() {
                        continue;
                    }
                    let ty = self.insts[p as usize].ty;
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        continue;
                    };
                    let mut key: Vec<(usize, V)> = Vec::with_capacity(incoming.len() + 1);
                    for &(v, from) in incoming {
                        key.push((from, resolve(&repl, v)));
                    }
                    key.sort_unstable();
                    // The type too: an undefined value of one type is not
                    // that of another.
                    key.push((ty.0 as usize, V::Global(u32::MAX)));
                    match joins.get(&key) {
                        Some(&first) => {
                            repl[p as usize] = Some(first);
                            changed = true;
                        }
                        None => {
                            joins.insert(key, V::Inst(p));
                        }
                    }
                }
            }
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            for i in body {
                map_operands(&mut self.insts[i as usize].op, |v| {
                    let v = resolve(&repl, v);
                    if !has_bits {
                        return v;
                    }
                    let bit = known_bit(&facts.bits, v);
                    changed |= bit != v;
                    bit
                });
                if !facts.compares.is_empty()
                    && let Op::Cmp(p, x, y) = self.insts[i as usize].op
                    && let Some(&holds) = facts.compares.get(&(p, x, y))
                {
                    repl[i as usize] = Some(if holds { yes } else { no });
                    changed = true;
                    continue;
                }
                if pr3510
                    && passes & LOADS != 0
                    && let Op::Load(ptr) = self.insts[i as usize].op
                    && let Some(&forwarded) = lds_forwarded.get(&ptr)
                    && self.type_of(forwarded) == self.insts[i as usize].ty
                {
                    repl[i as usize] = Some(forwarded);
                    changed = true;
                    continue;
                }
                if (fold || fold_ident)
                    && let Some(v) =
                        self.simplify_with(i, fold, fold_ident, &infos, &mut changed)
                {
                    repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                if let Some(minimum) = minimum
                    && let Some(v) = self.decided(i, minimum, &mut changed)
                {
                    repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                if pr3510 {
                    infos[i as usize] = self.compute_int_info(&infos, i);
                }
                let class = self.class(&effects, i);
                let unchanging = match class {
                    Effect::Pure => passes & REUSE != 0,
                    Effect::Reads => fixed
                        .as_ref()
                        .is_some_and(|(every, ff)| self.fixed_read(i, *every, ff)),
                    _ => false,
                };
                if unchanging {
                    match known.get_or_insert(&self.insts, &self.types, i, fold_ident) {
                        Lookup::Hit(first) => {
                            repl[i as usize] = Some(first);
                            changed = true;
                            continue;
                        }
                        Lookup::Inserted(hash) => known_undo.push((hash, i)),
                        Lookup::Unkeyable => {}
                    }
                }
                // Reads of memory, and wave operations (the same lanes run
                // the whole block): the block's own earlier one.
                if passes & LOADS != 0 && matches!(class, Effect::Reads | Effect::Lanes) {
                    let cache = if !pr3510 {
                        &mut res_read
                    } else if matches!(self.insts[i as usize].op, Op::Load(..)) {
                        &mut lds_read
                    } else if class == Effect::Lanes {
                        &mut lane_read
                    } else {
                        &mut res_read
                    };
                    if let Lookup::Hit(first) =
                        cache.get_or_insert(&self.insts, &self.types, i, fold_ident)
                        && (!pr3510 || self.type_of(first) == self.insts[i as usize].ty)
                    {
                        repl[i as usize] = Some(first);
                        changed = true;
                        continue;
                    }
                }
                if class == Effect::Writes {
                    if pr3510 {
                        match self.write_domain(i) {
                            WriteDomain::None => {}
                            WriteDomain::Lds => {
                                lds_read.clear();
                                lds_forwarded.clear();
                                if let Op::Store(ptr, val) = self.insts[i as usize].op {
                                    lds_forwarded.insert(ptr, val);
                                }
                            }
                            WriteDomain::Res => res_read.clear(),
                            WriteDomain::Lanes => lane_read.clear(),
                            WriteDomain::LdsAndRes => {
                                lds_read.clear();
                                lds_forwarded.clear();
                                res_read.clear();
                            }
                            WriteDomain::All => {
                                lds_read.clear();
                                lds_forwarded.clear();
                                res_read.clear();
                                lane_read.clear();
                            }
                        }
                    } else {
                        res_read.clear();
                    }
                }
                kept.push(i);
            }
            self.blocks[b].body = kept;
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                let c = resolve(&repl, c);
                let c = if has_bits { known_bit(&facts.bits, c) } else { c };
                self.blocks[b].term = Some(Term::CondBr(c, t, f));
            }
            steps.push(Step::Leave(known_mark, bits_mark, cmp_mark));
            for &c in tree.children[b].iter().rev() {
                steps.push(Step::Enter(c));
            }
        }
        if !changed {
            return false;
        }
        // Everything that read a replaced value reads its replacement
        // (joins read values from blocks walked after them).
        for blk in &mut self.blocks {
            blk.phis.retain(|&p| repl[p as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    /// Marks `1.0f32 / x` reciprocals as `arcp` candidates (`fast_math_sites`, `W10-PR3510`),
    /// strictly excluding `#3251` scoped SSR `rcp_rounded` reciprocals (whose float quotient
    /// is bitcast to `i32` for integer mantissa/exponent refinement) and `v_div_scale` chains.
    fn mark_pr3510_reciprocals(&mut self) {
        let reached = self.reached();
        let mut i32_inspected = vec![false; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &id in &blk.body {
                let inst = &self.insts[id as usize];
                let is_pure_transport = match inst.op {
                    Op::Cast(Cast::Bitcast, _) => {
                        matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                    }
                    Op::Select(..) | Op::Phi(_) => true,
                    _ => false,
                };
                if !is_pure_transport {
                    for_each_operand(&inst.op, |v| {
                        if let V::Inst(src) = v {
                            i32_inspected[src as usize] = true;
                        }
                    });
                }
            }
        }
        let mut rcp_inspected = vec![false; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &id in &blk.body {
                if let Op::Cast(Cast::Bitcast, V::Inst(src)) = self.insts[id as usize].op
                    && self.int_bits(self.insts[id as usize].ty) == Some(32)
                    && i32_inspected[id as usize]
                {
                    rcp_inspected[src as usize] = true;
                }
            }
        }
        // Scrub any pre-marked `#3251` `rcp_rounded` bit-inspected quotient from `fast_math_sites`.
        self.fast_math_sites.retain(|&id| !rcp_inspected.get(id as usize).copied().unwrap_or(false));
        let existing: std::collections::HashSet<u32> =
            self.fast_math_sites.iter().copied().collect();
        let mut to_mark = Vec::new();
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &id in &blk.body {
                let inst = &self.insts[id as usize];
                if matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                    && let Op::Bin(Bin::SDiv, V::Const(c), _) = inst.op
                    && matches!(self.consts[c as usize].1, Const::Float(0x3f80_0000))
                    && !rcp_inspected[id as usize]
                    && !existing.contains(&id)
                {
                    to_mark.push(V::Inst(id));
                }
            }
        }
        for v in to_mark {
            self.mark_fast_math(v);
        }
    }

    /// Coalesces consecutive scalar `dx.op.rawBufferLoad.{f32,i32}` (`mask=1`,
    /// `align=4`, `Extract(_, 0)`-only uses) within resource-store-free segments
    /// of a block into 2-, 3-, or 4-dword vector loads (`W10-PR3510`).
    fn vectorize_raw_loads_pr3510(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let effects = self.effects();
        let reached = self.reached();
        let tree = self.dominator_tree();
        let mut infos = vec![IntInfo::UNKNOWN; self.insts.len()];
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                infos[i as usize] = self.compute_int_info(&infos, i);
            }
        }
        let mut total_uses = vec![0u32; self.insts.len()];
        let mut extract0_uses: Vec<Vec<u32>> = vec![Vec::new(); self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &p in &blk.phis {
                for_each_operand(&self.insts[p as usize].op, |v| {
                    if let V::Inst(src) = v {
                        total_uses[src as usize] = total_uses[src as usize].saturating_add(1);
                    }
                });
            }
            for &id in &blk.body {
                let op = &self.insts[id as usize].op;
                if let Op::Extract(V::Inst(src), 0) = *op {
                    total_uses[src as usize] = total_uses[src as usize].saturating_add(1);
                    extract0_uses[src as usize].push(id);
                } else {
                    for_each_operand(op, |v| {
                        if let V::Inst(src) = v {
                            total_uses[src as usize] = total_uses[src as usize].saturating_add(1);
                        }
                    });
                }
            }
            if let Some(Term::CondBr(V::Inst(c), ..)) = blk.term {
                total_uses[c as usize] = total_uses[c as usize].saturating_add(1);
            }
        }

        #[derive(Clone, Copy)]
        struct Cand {
            id: u32,
            pos: usize,
            off: V,
            const_off: u32,
        }

        let mut changed = false;
        let mut removed = vec![false; self.insts.len()];

        for (b, is_reached) in reached.iter().enumerate() {
            if !*is_reached || self.blocks[b].body.is_empty() {
                continue;
            }
            let body_snapshot = self.blocks[b].body.clone();
            let mut pos_in_block: FxHashMap<u32, usize> = FxHashMap::default();
            pos_in_block.reserve(body_snapshot.len());
            for (pos, &id) in body_snapshot.iter().enumerate() {
                pos_in_block.insert(id, pos);
            }

            let mut groups: FxHashMap<(u32, V, Option<V>, Option<V>), Vec<Cand>> =
                FxHashMap::default();

            let flush_segment =
                |module: &mut Module,
                 groups: &mut FxHashMap<(u32, V, Option<V>, Option<V>), Vec<Cand>>,
                 pos_in_block: &FxHashMap<u32, usize>,
                 removed: &mut [bool],
                 changed: &mut bool| {
                    let mut drained: Vec<_> = groups.drain().collect();
                    drained.sort_by_key(|(_, cands)| {
                        cands.iter().map(|c| c.pos).min().unwrap_or(usize::MAX)
                    });
                    for ((_, _, _, base), mut cands) in drained {
                        if cands.len() < 2 {
                            continue;
                        }
                        cands.sort_by_key(|c| (c.const_off, c.pos));
                        cands.dedup_by_key(|c| c.const_off);
                        let mut idx = 0;
                        while idx < cands.len() {
                            let c0 = cands[idx].const_off;
                            if !c0.is_multiple_of(4) {
                                idx += 1;
                                continue;
                            }
                            let mut max_len = 1usize;
                            let limit = 4.min(cands.len() - idx);
                            while max_len < limit {
                                let Some(expect) = c0.checked_add(4 * max_len as u32) else {
                                    break;
                                };
                                if cands[idx + max_len].const_off != expect {
                                    break;
                                }
                                max_len += 1;
                            }
                            let mut matched = false;
                            for len in (2..=max_len).rev() {
                                let span = 4 * (len as u32 - 1);
                                let no_wrap = match base {
                                    None => c0.checked_add(span).is_some_and(|e| e <= 0x7FFF_FFB0),
                                    Some(bv) => {
                                        let bi = module.int_info(&infos, bv);
                                        u64::from(bi.max) + u64::from(c0) + u64::from(span)
                                            <= 0x7FFF_FFB0
                                            || {
                                                let tz = bi.zeros.trailing_ones().min(4);
                                                tz >= 3 && {
                                                    let align = 1u32 << tz;
                                                    (c0 & (align - 1)) + span < align
                                                }
                                            }
                                    }
                                };
                                if !no_wrap {
                                    continue;
                                }
                                let earliest = cands[idx..idx + len]
                                    .iter()
                                    .min_by_key(|c| c.pos)
                                    .expect("non-empty");
                                let off0 = cands[idx].off;
                                if let V::Inst(oid) = off0
                                    && pos_in_block.get(&oid).is_some_and(|&p| p >= earliest.pos)
                                {
                                    continue;
                                }
                                let new_mask = module.i8((1u8 << len) - 1);
                                let earliest_id = earliest.id;
                                if let Op::Call(_, args) =
                                    &mut module.insts[earliest_id as usize].op
                                {
                                    args[2] = off0;
                                    args[4] = new_mask;
                                }
                                for m in 0..len {
                                    let old_id = cands[idx + m].id;
                                    for &ex in &extract0_uses[old_id as usize] {
                                        module.insts[ex as usize].op =
                                            Op::Extract(V::Inst(earliest_id), m as u32);
                                    }
                                    if old_id != earliest_id {
                                        removed[old_id as usize] = true;
                                    }
                                }
                                *changed = true;
                                idx += len;
                                matched = true;
                                break;
                            }
                            if !matched {
                                idx += 1;
                            }
                        }
                    }
                };

            for (pos, &id) in body_snapshot.iter().enumerate() {
                let breaks = self.class(&effects, id) == Effect::Writes
                    && matches!(
                        self.write_domain(id),
                        WriteDomain::Res
                            | WriteDomain::LdsAndRes
                            | WriteDomain::All
                            | WriteDomain::Lanes
                    );
                if breaks {
                    flush_segment(self, &mut groups, &pos_in_block, &mut removed, &mut changed);
                    continue;
                }
                let Op::Call(f, ref args) = self.insts[id as usize].op else {
                    continue;
                };
                let fname = self.funcs[f as usize].name.as_str();
                if fname != "dx.op.rawBufferLoad.f32" && fname != "dx.op.rawBufferLoad.i32" {
                    continue;
                }
                if args.len() != 6
                    || total_uses[id as usize] == 0
                    || total_uses[id as usize] as usize != extract0_uses[id as usize].len()
                {
                    continue;
                }
                let is_undef = matches!(
                    args[3],
                    V::Const(ci) if matches!(self.consts[ci as usize].1, Const::Undef)
                );
                if !is_undef
                    || self.int_k(args[4]) != Some((8, 1))
                    || self.int_k(args[5]) != Some((32, 4))
                {
                    continue;
                }
                let handle = args[1];
                let off = args[2];
                let peel_umin = |v: V| -> V {
                    let V::Inst(k) = v else { return v };
                    let Op::Call(cf, ref cargs) = self.insts[k as usize].op else {
                        return v;
                    };
                    if self.funcs[cf as usize].name == "dx.op.binary.i32"
                        && cargs.len() == 3
                        && self.int_k(cargs[0]).is_some_and(|x| x.1 == 40)
                    {
                        if self.int_k(cargs[2]).is_some_and(|(_, x)| {
                            matches!(x as u32, 0x7FFF_FFC0 | 0x7FFF_FFB0)
                        }) {
                            return cargs[1];
                        }
                        if self.int_k(cargs[1]).is_some_and(|(_, x)| {
                            matches!(x as u32, 0x7FFF_FFC0 | 0x7FFF_FFB0)
                        }) {
                            return cargs[2];
                        }
                    }
                    v
                };
                let v = peel_umin(off);
                let (shift, v) = if let V::Inst(k) = v
                    && let Op::Bin(Bin::Add, x, y) = self.insts[k as usize].op
                {
                    if self.is_slot_shifts_val(y) {
                        (Some(y), peel_umin(x))
                    } else if self.is_slot_shifts_val(x) {
                        (Some(x), peel_umin(y))
                    } else {
                        (None, v)
                    }
                } else {
                    (None, v)
                };
                let (base, const_off) = if let Some((32, c)) = self.int_k(v) {
                    (None, c as u32)
                } else if let V::Inst(k) = v {
                    match self.insts[k as usize].op {
                        Op::Bin(Bin::Add, x, y) => {
                            if let Some((32, c)) = self.int_k(y) {
                                (Some(x), c as u32)
                            } else if let Some((32, c)) = self.int_k(x) {
                                (Some(y), c as u32)
                            } else {
                                (Some(v), 0)
                            }
                        }
                        Op::Bin(Bin::Or, x, y) => {
                            if let Some((32, c)) = self.int_k(y)
                                && (self.int_info(&infos, x).zeros & (c as u32)) == (c as u32)
                            {
                                (Some(x), c as u32)
                            } else if let Some((32, c)) = self.int_k(x)
                                && (self.int_info(&infos, y).zeros & (c as u32)) == (c as u32)
                            {
                                (Some(y), c as u32)
                            } else {
                                (Some(v), 0)
                            }
                        }
                        _ => (Some(v), 0),
                    }
                } else {
                    (Some(v), 0)
                };
                groups
                    .entry((f, handle, shift, base))
                    .or_default()
                    .push(Cand {
                        id,
                        pos,
                        off,
                        const_off,
                    });
            }
            flush_segment(self, &mut groups, &pos_in_block, &mut removed, &mut changed);
            self.blocks[b].body.retain(|&id| !removed[id as usize]);
        }
        changed
    }

    /// [`FOLD`]: a branch on a constant goes one way. The side not taken
    /// loses the branching block's values at its joins, and so do the joins
    /// of blocks that nothing reaches any more. Returns whether a branch
    /// changed.
    /// Output-store `(func, sig_id, col)` keys present in each block, for keeping
    /// DXIL-validator-required output stores syntactically reachable when pruning
    /// constant branches (e.g. a 0-vertex mesh shader whose `SV_Position` store
    /// sits under `tid < 0`).
    fn block_output_stores(&self) -> Vec<Vec<(u32, Option<u64>, Option<u64>)>> {
        let is_out_store: Vec<bool> = self
            .funcs
            .iter()
            .map(|f| {
                f.name.starts_with("dx.op.storeOutput.")
                    || f.name.starts_with("dx.op.storeVertexOutput.")
                    || f.name.starts_with("dx.op.storePrimitiveOutput.")
            })
            .collect();
        if !is_out_store.iter().any(|&x| x) {
            return Vec::new();
        }
        self.blocks
            .iter()
            .map(|blk| {
                blk.body
                    .iter()
                    .filter_map(|&i| {
                        let Op::Call(f, args) = &self.insts[i as usize].op else {
                            return None;
                        };
                        if !is_out_store[*f as usize] {
                            return None;
                        }
                        let sig = args.get(1).and_then(|&v| self.int_k(v)).map(|k| k.1);
                        let col = args.get(3).and_then(|&v| self.int_k(v)).map(|k| k.1);
                        Some((*f, sig, col))
                    })
                    .collect()
            })
            .collect()
    }

    fn prune(&mut self) -> bool {
        let out_stores = self.block_output_stores();
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(c, t, f)) = self.blocks[b].term else {
                continue;
            };
            // Both sides one block: two edges into it, left as they are.
            if t == f {
                continue;
            }
            let Some((_, k)) = self.int_k(c) else {
                continue;
            };
            let (taken, not) = if k != 0 { (t, f) } else { (f, t) };
            if !out_stores.is_empty() {
                let before_reached = self.reached();
                let mut before_keys = std::collections::HashSet::new();
                for (bi, stores) in out_stores.iter().enumerate() {
                    if before_reached[bi] {
                        before_keys.extend(stores.iter().copied());
                    }
                }
                let prev = self.blocks[b].term;
                self.blocks[b].term = Some(Term::Br(taken));
                let after_reached = self.reached();
                let mut after_keys = std::collections::HashSet::new();
                for (bi, stores) in out_stores.iter().enumerate() {
                    if after_reached[bi] {
                        after_keys.extend(stores.iter().copied());
                    }
                }
                if before_keys.len() != after_keys.len() {
                    self.blocks[b].term = prev;
                    continue;
                }
            } else {
                self.blocks[b].term = Some(Term::Br(taken));
            }
            changed = true;
            for n in 0..self.blocks[not].phis.len() {
                let p = self.blocks[not].phis[n];
                if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                    incoming.retain(|&(_, from)| from != b);
                }
            }
        }
        if !changed {
            return false;
        }
        let reached = self.reached();
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for (_, blk) in blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &p in &blk.phis {
                if let Op::Phi(incoming) = &mut insts[p as usize].op {
                    incoming.retain(|&(_, from)| reached[from]);
                }
            }
        }
        true
    }

    /// Whether instruction `i` must stay whatever reads it.
    pub(super) fn has_effect(&self, effects: &[Effect], i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
            Op::Call(f, _) => effects[*f as usize] == Effect::Writes,
            _ => false,
        }
    }

    /// [`DEAD`]: keeps the instructions with an effect, the branch
    /// conditions, and what they read, transitively; the rest leave their
    /// blocks. Blocks no branch reaches are emptied (they are not written).
    pub(super) fn drop_dead(&mut self) {
        let effects = self.effects();
        let reached = self.reached();
        let mut live = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |live: &mut [bool], work: &mut Vec<u32>, v: V| {
            if let V::Inst(i) = v
                && !live[i as usize]
            {
                live[i as usize] = true;
                work.push(i);
            }
        };
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &blk.body {
                if self.has_effect(&effects, i) {
                    mark(&mut live, &mut work, V::Inst(i));
                }
            }
            if let Some(Term::CondBr(c, ..)) = blk.term {
                mark(&mut live, &mut work, c);
            }
        }
        while let Some(i) = work.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut live, &mut work, v)
            });
        }
        for (b, blk) in self.blocks.iter_mut().enumerate() {
            if reached[b] {
                blk.body.retain(|&i| live[i as usize]);
                blk.phis.retain(|&i| live[i as usize]);
            } else {
                blk.body.clear();
                blk.phis.clear();
            }
        }
        self.drop_unused_functions();
        self.drop_unused_tables();
    }

    /// Retypes `i32` PHI nodes whose only incoming edges and non-PHI uses are
    /// `bitcast f32 <-> i32` (or constant float bit patterns / peer candidates)
    /// directly to `f32`, eliminating loop-edge bitcasts (`W10-PR3883`).
    fn retype_float_phis(&mut self) -> bool {
        let Some(i32t) = self
            .types
            .iter()
            .position(|t| *t == TypeDef::Int(32))
            .map(|i| Ty(i as u32))
        else {
            return false;
        };
        let Some(f32t) = self
            .types
            .iter()
            .position(|t| *t == TypeDef::Float)
            .map(|i| Ty(i as u32))
        else {
            return false;
        };

        let n_insts = self.insts.len();
        let mut is_cand = vec![false; n_insts];
        let mut init_cands: Vec<u32> = Vec::new();
        for blk in &self.blocks {
            for &p in &blk.phis {
                if self.insts[p as usize].ty == i32t
                    && matches!(&self.insts[p as usize].op, Op::Phi(inc) if !inc.is_empty())
                {
                    is_cand[p as usize] = true;
                    init_cands.push(p);
                }
            }
        }
        if init_cands.is_empty() {
            return false;
        }

        let mut non_phi_users: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        let mut phi_consumers: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        let mut phi_inputs: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        for blk in &self.blocks {
            for &p in &blk.phis {
                if let Op::Phi(inc) = &self.insts[p as usize].op {
                    for &(v, _) in inc {
                        if let V::Inst(src) = v
                            && is_cand[src as usize]
                        {
                            phi_consumers.entry(src).or_default().push(p);
                            if is_cand[p as usize] {
                                phi_inputs.entry(p).or_default().push(src);
                            }
                        }
                    }
                }
            }
            for &id in &blk.body {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v
                        && is_cand[src as usize]
                    {
                        non_phi_users.entry(src).or_default().push(id);
                    }
                });
            }
        }

        let is_bitcast_f32_to_i32 = |m: &Self, v: V| -> Option<V> {
            let V::Inst(src) = v else { return None };
            match m.insts[src as usize].op {
                Op::Cast(Cast::Bitcast, f_val) if m.type_of(f_val) == f32t => Some(f_val),
                _ => None,
            }
        };
        let is_bitcast_i32_to_f32 = |m: &Self, uid: u32, pid: u32| -> bool {
            matches!(
                m.insts[uid as usize].op,
                Op::Cast(Cast::Bitcast, V::Inst(src)) if src == pid && m.insts[uid as usize].ty == f32t
            )
        };

        for &p in &init_cands {
            let ok = non_phi_users
                .get(&p)
                .is_none_or(|us| us.iter().all(|&u| is_bitcast_i32_to_f32(self, u, p)));
            if !ok {
                is_cand[p as usize] = false;
            }
        }

        let prune = |m: &Self, is_cand: &mut [bool]| {
            let mut work = std::collections::VecDeque::new();
            let mut in_q = vec![false; n_insts];
            for &p in &init_cands {
                if is_cand[p as usize] {
                    work.push_back(p);
                    in_q[p as usize] = true;
                }
            }
            while let Some(p) = work.pop_front() {
                in_q[p as usize] = false;
                if !is_cand[p as usize] {
                    continue;
                }
                let consumers_ok = phi_consumers
                    .get(&p)
                    .is_none_or(|qs| qs.iter().all(|&q| is_cand[q as usize]));
                let inputs_ok = consumers_ok
                    && match &m.insts[p as usize].op {
                        Op::Phi(inc) => inc.iter().all(|&(v, _)| match v {
                            V::Inst(src) => {
                                is_cand[src as usize] || is_bitcast_f32_to_i32(m, v).is_some()
                            }
                            V::Const(c) => match m.consts[c as usize].1 {
                                Const::Int(bits) => {
                                    let b32 = bits as u32;
                                    !((b32 & 0x7fc0_0000) == 0x7f80_0000
                                        && (b32 & 0x003f_ffff) != 0)
                                }
                                Const::Undef => true,
                                _ => false,
                            },
                            _ => false,
                        }),
                        _ => false,
                    };
                if !inputs_ok {
                    is_cand[p as usize] = false;
                    for &q in phi_consumers.get(&p).into_iter().flatten() {
                        if is_cand[q as usize] && !in_q[q as usize] {
                            in_q[q as usize] = true;
                            work.push_back(q);
                        }
                    }
                    for &src in phi_inputs.get(&p).into_iter().flatten() {
                        if is_cand[src as usize] && !in_q[src as usize] {
                            in_q[src as usize] = true;
                            work.push_back(src);
                        }
                    }
                }
            }
        };
        prune(self, &mut is_cand);

        let mut reaches_bitcast = vec![false; n_insts];
        let mut rq = std::collections::VecDeque::new();
        for &p in &init_cands {
            if is_cand[p as usize] && !non_phi_users.get(&p).is_none_or(Vec::is_empty) {
                reaches_bitcast[p as usize] = true;
                rq.push_back(p);
            }
        }
        while let Some(q) = rq.pop_front() {
            for &src in phi_inputs.get(&q).into_iter().flatten() {
                if is_cand[src as usize] && !reaches_bitcast[src as usize] {
                    reaches_bitcast[src as usize] = true;
                    rq.push_back(src);
                }
            }
        }
        for &p in &init_cands {
            is_cand[p as usize] &= reaches_bitcast[p as usize];
        }
        prune(self, &mut is_cand);

        let mut cand_list: Vec<u32> = init_cands
            .iter()
            .copied()
            .filter(|&p| is_cand[p as usize])
            .collect();
        if cand_list.is_empty() {
            return false;
        }
        cand_list.sort_unstable();

        let mut repl: Vec<Option<V>> = vec![None; n_insts];
        for &p in &cand_list {
            if let Some(users) = non_phi_users.get(&p) {
                for &u in users {
                    repl[u as usize] = Some(V::Inst(p));
                }
            }
        }
        let mut new_phis: Vec<(u32, Vec<(V, usize)>)> = Vec::with_capacity(cand_list.len());
        for &p in &cand_list {
            let Op::Phi(inc) = self.insts[p as usize].op.clone() else {
                continue;
            };
            let mut next_inc = Vec::with_capacity(inc.len());
            for (v, pred_blk) in inc {
                let mapped = match v {
                    V::Inst(src) if is_cand[src as usize] => V::Inst(src),
                    V::Inst(src) => match self.insts[src as usize].op {
                        Op::Cast(Cast::Bitcast, f_val) => resolve(&repl, f_val),
                        _ => unreachable!(),
                    },
                    V::Const(c) => match self.consts[c as usize].1 {
                        Const::Int(bits) => self.f32(bits as u32),
                        Const::Undef => self.undef(f32t),
                        _ => unreachable!(),
                    },
                    _ => unreachable!(),
                };
                next_inc.push((mapped, pred_blk));
            }
            new_phis.push((p, next_inc));
        }
        for (p, next_inc) in new_phis {
            self.insts[p as usize].ty = f32t;
            self.insts[p as usize].op = Op::Phi(next_inc);
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&id| repl[id as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    /// See [`Usage`]: over the blocks reached from the entry.
    pub(crate) fn usage(&self) -> Usage {
        let mut u = Usage::default();
        let reached = self.reached();
        let wide = |ty: Ty| self.types[ty.0 as usize] == TypeDef::Int(64);
        let mut call_kind = Vec::with_capacity(self.funcs.len());
        let mut annotate_id = None;
        for (idx, f) in self.funcs.iter().enumerate() {
            let full = f.name.as_str();
            if full == "dx.op.annotateHandle" {
                annotate_id = Some(idx as u32);
            }
            let name = full.strip_prefix("dx.op.").unwrap_or(full);
            let kind = if name.starts_with("wave") || name.starts_with("quad") {
                UsageCall::Wave
            } else if name == "createHandleFromHeap" {
                UsageCall::Heap
            } else if name.starts_with("atomic") && name.ends_with(".i64") {
                UsageCall::Atomic64
            } else if name == "allocateRayQuery" || name.starts_with("rayQuery_") {
                UsageCall::RayQuery
            } else if name == "annotateHandle" {
                UsageCall::AnnotateHandle
            } else if name.starts_with("textureLoad") || name.starts_with("bufferLoad") {
                UsageCall::TypedLoad
            } else {
                UsageCall::Other
            };
            call_kind.push(kind);
        }
        // The first field of a handle's annotation: its kind, with the UAV
        // bit; the second: the component type and count.
        let annotation = |h: V| -> Option<(i64, i64)> {
            let target = annotate_id?;
            let V::Inst(a) = h else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            if *f != target {
                return None;
            }
            let V::Const(props) = *args.get(2)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
                return None;
            };
            match (
                &self.consts[fields[0] as usize].1,
                &self.consts[fields[1] as usize].1,
            ) {
                (Const::Int(kind), Const::Int(components)) => Some((*kind, *components)),
                _ => None,
            }
        };
        for (_, blk) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &i in blk.phis.iter().chain(&blk.body) {
                let inst = &self.insts[i as usize];
                u.int64 |= wide(inst.ty);
                for_each_operand(&inst.op, |v| u.int64 |= wide(self.type_of(v)));
                let Op::Call(f, args) = &inst.op else {
                    continue;
                };
                match call_kind[*f as usize] {
                    UsageCall::Wave => u.wave_ops = true,
                    UsageCall::Heap => match args.get(2).and_then(|&s| self.int_k(s)) {
                        Some((_, 0)) => u.heap_views = true,
                        _ => u.heap_samplers = true,
                    },
                    UsageCall::Atomic64 => u.atomic64 = true,
                    UsageCall::RayQuery => u.raytracing_tier_1_1 = true,
                    UsageCall::AnnotateHandle => {
                        if let Some((kind, _)) = annotation(V::Inst(i))
                            && (kind & 0xff) == 16
                        {
                            u.raytracing_tier_1_1 = true;
                        }
                    }
                    UsageCall::TypedLoad => {
                        u.typed_uav_loads |= args.get(1).and_then(|&h| annotation(h)).is_none_or(
                            |(kind, components)| kind & 0x1000 != 0 && components >> 8 & 0xff > 1,
                        );
                    }
                    UsageCall::Other => {}
                }
            }
        }
        u
    }

    /// A constant table no remaining load reads leaves the module (the
    /// validator refuses an internal declaration nothing uses). Shared
    /// memory stays declared whether it is read or not.
    fn drop_unused_tables(&mut self) {
        let mut used: Vec<bool> = self.globals.iter().map(|g| g.init.is_none()).collect();
        if used.iter().all(|&u| u) {
            return;
        }
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Global(g) = v {
                        used[g as usize] = true;
                    }
                });
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Global(g)) = md {
                used[*g as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.globals.retain(|_| {
            old += 1;
            used[old - 1]
        });
        let renumber = |v: V| match v {
            V::Global(g) if used[g as usize] => V::Global(new[g as usize]),
            v => v,
        };
        for inst in &mut self.insts {
            map_operands(&mut inst.op, renumber);
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = renumber(*v);
            }
        }
    }

    /// Declarations no remaining call names leave the module (the validator
    /// refuses an external function nothing uses); the others keep their
    /// order, so `main` stays function 0.
    fn drop_unused_functions(&mut self) {
        let mut used: Vec<bool> = self.funcs.iter().map(|f| f.body).collect();
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                if let Op::Call(f, _) = self.insts[i as usize].op {
                    used[f as usize] = true;
                }
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                used[*f as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.funcs.retain(|_| {
            old += 1;
            used[old - 1]
        });
        self.func_ids = self
            .funcs
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i as u32))
            .collect();
        // Instructions that left their block keep a stale number: nothing
        // reads them again.
        for inst in &mut self.insts {
            if let Op::Call(f, _) = &mut inst.op
                && used[*f as usize]
            {
                *f = new[*f as usize];
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                *f = new[*f as usize];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn half_conversion_only_needs_the_low_bits_of_its_input() {
        let mut m = Module::default();
        let word = m.int(32);
        let float = m.float();
        let signature = m.func_ty(float, vec![word, word]);
        let convert = m.function("dx.op.legacyF16ToF32", signature, Some(Attr::ReadNone), false);
        let block = m.new_block();
        let input = m.undef(word);
        let opcode = m.i32(131);
        for (bits, reversed, redundant) in [(0xffff, false, true), (0x8000ffff, true, true), (0xfffe, false, false)] {
            let mask = m.i32(bits);
            let (a, b) = if reversed { (mask, input) } else { (input, mask) };
            let masked = m.bin(block, Bin::And, a, b);
            let V::Inst(call) = m.call(block, convert, vec![opcode, masked]) else { unreachable!() };
            let mut changed = false;
            m.simplify(call, &mut changed);
            let Op::Call(_, args) = &m.insts[call as usize].op else { unreachable!() };
            assert_eq!(changed, redundant);
            assert_eq!(args[1], if redundant { input } else { masked });
        }
    }

    #[test]
    fn bits_pass_elides_redundant_umin_clamp_and_folds_sign_test() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        let umin = m.function("dx.op.binary.i32", bin_ty, Some(Attr::ReadNone), false);
        let void_ty = m.void();
        let sink_ty = m.func_ty(void_ty, vec![i32t]);
        let sink = m.function("test.sink", sink_ty, Some(Attr::NoUnwind), false);
        let b = m.new_block();
        let x = m.undef(i32t);
        let m255 = m.i32(0xff);
        let masked = m.bin(b, Bin::And, x, m255);
        let k40 = m.i32(40);
        let limit = m.i32(1024);
        let clamped = m.call(b, umin, vec![k40, masked, limit]);
        m.call(b, sink, vec![clamped]);
        let k31 = m.i32(31);
        let k0 = m.i32(0);
        let top = m.bin(b, Bin::LShr, x, k31);
        let is_neg = m.cmp(b, pred::NE, top, k0);
        let k1 = m.i32(1);
        let sel = m.select(b, is_neg, k1, k0);
        m.call(b, sink, vec![sel]);
        m.terminate(b, Term::Ret);
        m.optimise(DEAD | FOLD | BITS);
        let umin_calls = m.blocks[b].body.iter().filter(|&&id| matches!(m.insts[id as usize].op, Op::Call(f, _) if m.funcs[f as usize].name == "dx.op.binary.i32")).count();
        assert_eq!(umin_calls, 0, "BITS must eliminate UMin(x & 0xff, 1024)");
        let slt_cmps = m.blocks[b].body.iter().filter(|&&id| matches!(m.insts[id as usize].op, Op::Cmp(pred::SLT, a, b) if a == x && b == k0)).count();
        assert_eq!(slt_cmps, 1, "BITS must simplify (x >> 31) != 0 to x < 0");
    }

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    enum RefKey {
        Bin(u8, V, V),
        Cast(u8, Ty, V),
        Cmp(u8, V, V),
        Select(V, V, V),
        Extract(V, u32),
        Call(u32, Vec<V>),
        Gep(Ty, V, Vec<V>),
        Load(V),
    }

    fn ref_key(insts: &[Inst], types: &[TypeDef], i: u32) -> Option<RefKey> {
        let inst = &insts[i as usize];
        Some(match &inst.op {
            Op::Bin(op, a, b) => {
                let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                    && matches!(types[inst.ty.0 as usize], TypeDef::Int(_));
                let (a, b) = if commutes && b < a { (*b, *a) } else { (*a, *b) };
                RefKey::Bin(*op as u8, a, b)
            }
            Op::Cast(op, v) => RefKey::Cast(*op as u8, inst.ty, *v),
            Op::Cmp(p, a, b) => RefKey::Cmp(*p, *a, *b),
            Op::Select(c, t, f) => RefKey::Select(*c, *t, *f),
            Op::Extract(a, n) => RefKey::Extract(*a, *n),
            Op::Call(f, args) => RefKey::Call(*f, args.clone()),
            Op::Gep(ty, p, idx) => RefKey::Gep(*ty, *p, idx.clone()),
            Op::Load(p) => RefKey::Load(*p),
            _ => return None,
        })
    }

    #[test]
    fn inst_set_backward_shift_matches_hashmap_across_stress_ops() {
        let types = vec![TypeDef::Int(32), TypeDef::Float, TypeDef::Int(1)];
        let (i32t, f32t, i1t) = (Ty(0), Ty(1), Ty(2));

        // Build a diverse pool of instructions covering all 8 keyable Op variants
        // (including commutative int vs non-commutative float Bin, duplicate Calls/Geps)
        // plus unkeyable Phi/Store.
        let mut insts = Vec::new();
        let vals = [V::Const(0), V::Const(1), V::Const(2), V::Const(3), V::Const(4), V::Const(5)];
        for round in 0..3 {
            for &a in &vals {
                for &b in &vals {
                    // Commutative int Add (reversed on round 1 -> must collide!)
                    let (x, y) = if round == 1 { (b, a) } else { (a, b) };
                    insts.push(Inst { ty: i32t, op: Op::Bin(Bin::Add, x, y) });
                    // Non-commutative float Add (reversed -> must NOT collide when a != b!)
                    insts.push(Inst { ty: f32t, op: Op::Bin(Bin::Add, x, y) });
                    // Non-commutative int Sub
                    insts.push(Inst { ty: i32t, op: Op::Bin(Bin::Sub, x, y) });
                }
            }
            for k in 0..16u32 {
                insts.push(Inst { ty: f32t, op: Op::Cast(Cast::Bitcast, vals[(k % 6) as usize]) });
                insts.push(Inst { ty: i1t, op: Op::Cmp(pred::EQ, vals[(k % 6) as usize], vals[((k + 1) % 6) as usize]) });
                insts.push(Inst { ty: i32t, op: Op::Select(vals[0], vals[(k % 6) as usize], vals[((k + 2) % 6) as usize]) });
                insts.push(Inst { ty: i32t, op: Op::Extract(vals[(k % 6) as usize], k % 4) });
                insts.push(Inst { ty: i32t, op: Op::Call(k % 3, vec![vals[0], vals[(k % 6) as usize], vals[((k + 3) % 6) as usize]]) });
                insts.push(Inst { ty: i32t, op: Op::Gep(i32t, V::Global(0), vec![vals[0], vals[(k % 6) as usize]]) });
                insts.push(Inst { ty: i32t, op: Op::Load(vals[(k % 6) as usize]) });
            }
            insts.push(Inst { ty: i32t, op: Op::Phi(vec![(vals[0], 0)]) });
            insts.push(Inst { ty: i32t, op: Op::Store(vals[0], vals[1]) });
        }

        let mut set = InstSet::default();
        let mut ref_map: HashMap<RefKey, V> = HashMap::new();
        let mut active: Vec<(u64, u32, RefKey)> = Vec::new();
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for step in 0..2_000 {
            let action = next() % 10;
            if action == 0 && !active.is_empty() && step % 37 == 0 {
                set.clear();
                ref_map.clear();
                active.clear();
                assert_eq!(set.len, 0);
            } else if action < 4 && !active.is_empty() {
                // Remove from arbitrary position to exercise backward-shift across wrap boundaries.
                let pos = (next() as usize) % active.len();
                let (hash, idx, key) = active.swap_remove(pos);
                set.remove(hash, idx);
                let removed = ref_map.remove(&key);
                assert_eq!(removed, Some(V::Inst(idx)));
                assert_eq!(set.len, ref_map.len());
            } else {
                let idx = (next() as usize % insts.len()) as u32;
                let rk = ref_key(&insts, &types, idx);
                match (set.get_or_insert(&insts, &types, idx, false), rk) {
                    (Lookup::Unkeyable, None) => {}
                    (Lookup::Hit(got), Some(key)) => {
                        assert_eq!(ref_map.get(&key).copied(), Some(got));
                    }
                    (Lookup::Inserted(hash), Some(key)) => {
                        assert!(ref_map.insert(key.clone(), V::Inst(idx)).is_none());
                        active.push((hash, idx, key));
                    }
                    other => panic!("InstSet/HashMap divergence at step {step}: {other:?}"),
                }
                assert_eq!(set.len, ref_map.len());
            }
        }
        // Drain everything in reverse (LIFO dominator-tree pattern).
        while let Some((hash, idx, key)) = active.pop() {
            set.remove(hash, idx);
            assert_eq!(ref_map.remove(&key), Some(V::Inst(idx)));
        }
        assert_eq!(set.len, 0);
        assert!(ref_map.is_empty());
    }

    fn build_random_module(seed: u64) -> Module {
        let mut rng = seed ^ 0x517c_c1b7_2722_0a95;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let mut m = Module::default();
        let void = m.void();
        let i1t = m.int(1);
        let i8t = m.int(8);
        let i32t = m.int(32);
        let f32t = m.float();
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let ptr_i8 = m.ptr(i8t);
        let handle_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
        let res_ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let _main = m.function("main", main_ty, None, true);

        let f_bind_ty = m.func_ty(handle_ty, vec![i32t, bind_ty, i32t, i1t]);
        m.ptr(f_bind_ty);
        let f_bind = m.function("dx.op.createHandleFromBinding", f_bind_ty, Some(Attr::ReadNone), false);

        let f_ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
        m.ptr(f_ann_ty);
        let f_ann = m.function("dx.op.annotateHandle", f_ann_ty, Some(Attr::ReadNone), false);

        let f_load_ty = m.func_ty(res_ret, vec![i32t, handle_ty, i32t, i32t, i8t, i32t]);
        m.ptr(f_load_ty);
        let f_load = m.function("dx.op.rawBufferLoad.i32", f_load_ty, Some(Attr::ReadOnly), false);

        let f_store_ty = m.func_ty(void, vec![i32t, handle_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t]);
        m.ptr(f_store_ty);
        let f_store = m.function("dx.op.rawBufferStore.i32", f_store_ty, Some(Attr::NoUnwind), false);

        let f_bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(f_bin_ty);
        let f_bin = m.function("dx.op.binary.i32", f_bin_ty, Some(Attr::ReadNone), false);

        let f_wave_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(f_wave_ty);
        let f_wave = m.function("dx.op.waveReadLaneFirst.i32", f_wave_ty, Some(Attr::ReadOnly), false);

        // Unused function + unused constant table to exercise DEAD cleanup.
        let f_dead_ty = m.func_ty(i32t, vec![i32t]);
        m.ptr(f_dead_ty);
        let _f_dead = m.function("dx.op.unusedHelper", f_dead_ty, Some(Attr::ReadNone), false);
        let arr_ty = m.array(4, i32t);
        let c0 = m.i32(0);
        let c1 = m.i32(1);
        let c2 = m.i32(2);
        let c3 = m.i32(3);
        let tbl_init = m.aggregate(arr_ty, &[c0, c1, c2, c3]);
        let live_tbl = m.constant_global("live_tbl", tbl_init);
        let _dead_tbl = m.constant_global("dead_tbl", tbl_init);
        let lds = m.global("lds", arr_ty, 3);

        let b_entry = m.new_block();
        let b_then = m.new_block();
        let b_else = m.new_block();
        let b_join = m.new_block();
        let b_loop = m.new_block();
        let b_exit = m.new_block();

        let slot = m.i32(u32::from(SLOT_TABLES));
        let space = m.i32(ROOT_CBV_SPACE);
        let srv_cls = m.i8(0);
        let uav_cls = m.i8(1);
        let bind_srv = m.aggregate(bind_ty, &[slot, slot, space, srv_cls]);
        let bind_uav = m.aggregate(bind_ty, &[c1, c1, space, uav_cls]);
        let c11 = m.i32(11);
        let c16 = m.i32(16);
        let op_bind = m.i32(217);
        let op_ann = m.i32(216);
        let op_load = m.i32(139);
        let op_store = m.i32(140);
        let op_bin = m.i32(40);
        let op_wave = m.i32(118);
        let b_false = m.bool(false);
        let props = m.aggregate(props_ty, &[c11, c0]);
        let h_raw = m.call(b_entry, f_bind, vec![op_bind, bind_srv, slot, b_false]);
        let h_srv = m.call(b_entry, f_ann, vec![op_ann, h_raw, props]);
        let h_uav_raw = m.call(b_entry, f_bind, vec![op_bind, bind_uav, c1, b_false]);
        let h_uav = m.call(b_entry, f_ann, vec![op_ann, h_uav_raw, props]);

        let undef = m.undef(i32t);
        let mask15 = m.i8(15);
        let four = m.i32(4);
        let mut pool: Vec<V> = vec![c0, c1, c2, c3];

        // Entry: fixed loads, ALU, branch facts (And / Cmp).
        for k in 0..8 {
            let off = m.i32(((next() % 4) as u32) * 4);
            let r = m.call(b_entry, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
            let v = m.extract(b_entry, r, (k % 4) as u32);
            pool.push(v);
        }
        let cmp_a = m.cmp(b_entry, pred::IULT, pool[4], pool[5]);
        let cmp_b = m.cmp(b_entry, pred::NE, pool[6], c0);
        let cond = m.bin(b_entry, Bin::And, cmp_a, cmp_b);
        m.terminate(b_entry, Term::CondBr(cond, b_then, b_else));

        // Both branches emit redundant ALU, opposite compares, selects, casts, GEPs, loads, waves.
        let mut branch_out = [c0; 2];
        for (bi, &blk) in [b_then, b_else].iter().enumerate() {
            let mut local = pool.clone();
            for _ in 0..24 {
                let a = local[next() as usize % local.len()];
                let b = local[next() as usize % local.len()];
                let v = match next() % 8 {
                    0 => m.bin(blk, Bin::Add, a, b),
                    1 => m.bin(blk, Bin::Xor, a, b),
                    2 => m.bin(blk, Bin::And, a, b),
                    3 => {
                        let f = m.cast(blk, Cast::Bitcast, a, f32t);
                        m.cast(blk, Cast::Bitcast, f, i32t)
                    }
                    4 => {
                        let c = m.cmp(blk, pred::IUGE, pool[4], pool[5]);
                        m.select(blk, c, a, b)
                    }
                    5 => {
                        let off = m.i32(((next() % 4) as u32) * 4);
                        let r = m.call(blk, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
                        m.extract(blk, r, 0)
                    }
                    6 => m.call(blk, f_bin, vec![op_bin, a, b]),
                    _ => {
                        let p = m.element(blk, live_tbl, c1);
                        m.load(blk, p)
                    }
                };
                local.push(v);
            }
            let last_v = *local.last().unwrap();
            let w1 = m.call(blk, f_wave, vec![op_wave, last_v]);
            let w2 = m.call(blk, f_wave, vec![op_wave, last_v]);
            let sum = m.bin(blk, Bin::Add, w1, w2);
            if bi == 0 && seed.is_multiple_of(2) {
                let p = m.element(blk, lds, c0);
                m.store(blk, p, sum);
            }
            branch_out[bi] = sum;
            m.terminate(blk, Term::Br(b_join));
        }

        // Duplicate phis in join block -> REUSE deduplicates them.
        let p1 = m.phi(b_join, i32t);
        let p2 = m.phi(b_join, i32t);
        m.set_phi(p1, vec![(branch_out[0], b_then), (branch_out[1], b_else)]);
        m.set_phi(p2, vec![(branch_out[1], b_else), (branch_out[0], b_then)]);
        let joined = m.bin(b_join, Bin::Add, p1, p2);
        // Constant branch on some seeds to exercise prune().
        if seed.is_multiple_of(3) {
            let always = m.bool(true);
            m.terminate(b_join, Term::CondBr(always, b_loop, b_exit));
        } else {
            m.terminate(b_join, Term::Br(b_loop));
        }

        // Loop with induction phi + invariant table read.
        let l_phi = m.phi(b_loop, i32t);
        let inv_r = m.call(b_loop, f_load, vec![op_load, h_srv, c0, undef, mask15, four]);
        let inv_v = m.extract(b_loop, inv_r, 0);
        let l_next = m.bin(b_loop, Bin::Add, l_phi, inv_v);
        let l_cmp = m.cmp(b_loop, pred::IULT, l_next, c16);
        m.set_phi(l_phi, vec![(joined, b_join), (l_next, b_loop)]);
        m.terminate(b_loop, Term::CondBr(l_cmp, b_loop, b_exit));

        let exit_phi = m.phi(b_exit, i32t);
        if seed.is_multiple_of(3) {
            m.set_phi(exit_phi, vec![(joined, b_join), (l_next, b_loop)]);
        } else {
            m.set_phi(exit_phi, vec![(l_next, b_loop)]);
        }
        m.call(
            b_exit,
            f_store,
            vec![op_store, h_uav, c0, undef, exit_phi, exit_phi, exit_phi, exit_phi, mask15, four],
        );
        m.terminate(b_exit, Term::Ret);
        m
    }

    #[test]
    fn optimise_usage_and_write_are_deterministic_across_random_modules() {
        for seed in 0..50u64 {
            let mut m1 = build_random_module(seed);
            let mut m2 = build_random_module(seed);
            m1.optimise(ALL);
            m2.optimise(ALL);
            assert_eq!(m1.usage(), m2.usage());
            m1.single_latches();
            m2.single_latches();
            let b1 = m1.write();
            let b2 = m2.write();
            assert_eq!(b1, b2, "non-deterministic output on seed {seed}");
            assert!(b1.starts_with(b"BC\xC0\xDE"));
            // Unused helper function & unused constant table must be dropped.
            assert!(!m1.funcs.iter().any(|f| f.name == "dx.op.unusedHelper"));
            assert!(!m1.globals.iter().any(|g| g.name == "dead_tbl"));
        }
    }

    #[test]
    #[ignore = "release microbenchmark"]
    fn benchmark_bitcode_opt_and_write() {
        use std::hint::black_box;
        use std::time::Instant;

        // 1) Print combined digest of 50 seeded modules (for cross-branch bit-exact checks).
        let mut digest = blake3::Hasher::new();
        for seed in 0..50u64 {
            let mut m = build_random_module(seed);
            m.optimise(ALL);
            let u = m.usage();
            m.single_latches();
            let bytes = m.write();
            digest.update(&[
                u8::from(u.wave_ops),
                u8::from(u.int64),
                u8::from(u.typed_uav_loads),
                u8::from(u.heap_views),
                u8::from(u.heap_samplers),
                u8::from(u.atomic64),
            ]);
            digest.update(&(bytes.len() as u64).to_le_bytes());
            digest.update(&bytes);
        }
        println!("50-module blake3={}", digest.finalize().to_hex());

        // 2) Benchmark building + optimising + writing 2,000 complex modules.
        let t0 = Instant::now();
        let mut total_bytes = 0usize;
        for seed in 0..2_000u64 {
            let mut m = build_random_module(seed);
            m.optimise(ALL);
            let _ = black_box(m.usage());
            m.single_latches();
            total_bytes += black_box(m.write()).len();
        }
        let elapsed_mod = t0.elapsed();

        // 3) Benchmark large single-shader lowering + opt + write (200 shaders × 400 loop steps).
        let mut big_digest = blake3::Hasher::new();
        let t1 = Instant::now();
        let mut big_bytes = 0usize;
        for k in 0..200u32 {
            let mut s = crate::emit::shader::Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let b = s.entry;
            let h_srv = s.root_srv_handle(0);
            let h_uav = s.root_uav_handle(1);
            let undef = s.m.undef(s.t.i32);
            let mask = s.m.i8(15);
            let four = s.m.i32(4);
            let mut acc = s.m.i32(k);
            for step in 0..400u32 {
                let off = s.m.i32((step % 32) * 4);
                let r = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret, 139, &[h_srv, off, undef, mask, four]);
                let v0 = s.m.extract(b, r, 0);
                let v1 = s.m.extract(b, r, 1);
                let m0 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v0, v1]);
                let m1 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v0, v1]);
                let sum = s.m.bin(b, Bin::Add, m0, m1);
                acc = s.m.bin(b, Bin::Xor, acc, sum);
            }
            let out_off = s.m.i32(0);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[h_uav, out_off, undef, acc, acc, acc, acc, mask, four]);
            s.m.terminate(b, Term::Ret);
            let dxil = black_box(s.finish());
            if k < 4 {
                big_digest.update(&dxil);
            }
            big_bytes += dxil.len();
        }
        let elapsed_big = t1.elapsed();
        println!("large-shader blake3={}", big_digest.finalize().to_hex());

        println!(
            "2000 complex modules (build+opt+usage+write): {:.2}ms ({total_bytes} bytes)",
            elapsed_mod.as_secs_f64() * 1e3
        );
        println!(
            "200 large shaders (Shader::op+opt+write+md5): {:.2}ms ({big_bytes} bytes)",
            elapsed_big.as_secs_f64() * 1e3
        );
    }
}

#[cfg(test)]
mod w6_mesh_f16_opt_tests {
    use super::*;
    use crate::emit::bitcode::{Attr, Bin, Cast, Module, Op, Term};
    use crate::emit::with_mesh_f16_intrinsic_sram;

    fn build_pack_unpack_module(unsafe_lo: bool) -> (Module, u32) {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let i16t = m.int(16);
        let f32t = m.float();
        let f16t = m.half();
        let src_f_ty = m.func_ty(f32t, vec![i32t]);
        let src_f = m.function("src_f32", src_f_ty, Some(Attr::NoUnwind), false);
        let src_i_ty = m.func_ty(i32t, vec![]);
        let src_i = m.function("src_i32", src_i_ty, Some(Attr::NoUnwind), false);
        let leg_ty = m.func_ty(f32t, vec![i32t, i32t]);
        let leg = m.function("dx.op.legacyF16ToF32", leg_ty, Some(Attr::ReadNone), false);
        let sink_ty = m.func_ty(void, vec![f16t, f16t]);
        let sink = m.function("sink", sink_ty, Some(Attr::NoUnwind), false);
        let V::Func(sink_id) = sink else { unreachable!() };
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let c0 = m.i32(0);
        let c1 = m.i32(1);
        let f0 = m.call(b, src_f, vec![c0]);
        let f1 = m.call(b, src_f, vec![c1]);
        let raw_lo = m.call(b, src_i, vec![]);

        let h0 = m.cast(b, Cast::FpTrunc, f0, f16t);
        let h1 = m.cast(b, Cast::FpTrunc, f1, f16t);
        let b0 = m.cast(b, Cast::Bitcast, h0, i16t);
        let b1 = m.cast(b, Cast::Bitcast, h1, i16t);
        let z0 = m.cast(b, Cast::ZExt, b0, i32t);
        let z1 = m.cast(b, Cast::ZExt, b1, i32t);
        let lo = if unsafe_lo { raw_lo } else { z0 };
        let k16 = m.i32(16);
        let sh = m.bin(b, Bin::Shl, z1, k16);
        let packed = m.bin(b, Bin::Or, lo, sh);
        let hi_u32 = m.bin(b, Bin::LShr, packed, k16);
        let op131 = m.i32(131);
        let wide_hi = m.call(b, leg, vec![op131, hi_u32]);
        let rt_hi = m.cast(b, Cast::FpTrunc, wide_hi, f16t);
        let lo16 = m.cast(b, Cast::Trunc, packed, i16t);
        let lo_h = m.cast(b, Cast::Bitcast, lo16, f16t);
        m.call(b, sink, vec![lo_h, rt_hi]);
        m.blocks[b].term = Some(Term::Ret);
        (m, sink_id)
    }

    #[test]
    fn w6_opt_folds_pack_unpack_and_roundtrip_only_when_enabled() {
        let (mut m_off, _) = build_pack_unpack_module(false);
        with_mesh_f16_intrinsic_sram(false, || m_off.optimise(ALL));
        assert!(
            m_off.insts.iter().any(|inst| matches!(inst.op, Op::Call(f, _) if m_off.funcs[f as usize].name == "dx.op.legacyF16ToF32")),
            "default-OFF must not rewrite legacyF16ToF32"
        );

        let (mut m_on, _) = build_pack_unpack_module(false);
        with_mesh_f16_intrinsic_sram(true, || m_on.optimise(ALL));
        let live = m_on.live();
        assert!(
            !m_on.insts.iter().enumerate().any(|(idx, inst)| live[idx] && matches!(inst.op, Op::Call(f, _) if m_on.funcs[f as usize].name == "dx.op.legacyF16ToF32")),
            "ON must eliminate legacyF16ToF32 on packed fptrunc half"
        );
        let sink_call = m_on
            .insts
            .iter()
            .enumerate()
            .find_map(|(idx, inst)| match &inst.op {
                Op::Call(f, args) if live[idx] && m_on.funcs[*f as usize].name == "sink" => Some(args.clone()),
                _ => None,
            })
            .expect("sink call present");
        for arg in sink_call {
            let V::Inst(ai) = arg else { panic!("expected FpTrunc inst, got {arg:?}") };
            assert!(
                matches!(m_on.insts[ai as usize].op, Op::Cast(Cast::FpTrunc, _)),
                "expected direct FpTrunc, got {:?}",
                m_on.insts[ai as usize].op
            );
        }
    }

    #[test]
    fn w6_opt_does_not_fold_high_half_when_low_bits_16_31_unproven() {
        let (mut m_on, _) = build_pack_unpack_module(true);
        with_mesh_f16_intrinsic_sram(true, || m_on.optimise(ALL));
        let live = m_on.live();
        assert!(
            m_on.insts.iter().enumerate().any(|(idx, inst)| live[idx] && matches!(inst.op, Op::Call(f, _) if m_on.funcs[f as usize].name == "dx.op.legacyF16ToF32")),
            "must NOT drop high bits of unproven low operand"
        );
    }

    #[test]
    fn w6_opt_does_not_fold_fptrunc_fpext_on_raw_bitcast_snan() {
        let mut m = Module::default();
        let void = m.void();
        let i16t = m.int(16);
        let f32t = m.float();
        let f16t = m.half();
        let src_ty = m.func_ty(i16t, vec![]);
        let src = m.function("src_i16", src_ty, Some(Attr::NoUnwind), false);
        let sink_ty = m.func_ty(void, vec![f16t]);
        let sink = m.function("sink", sink_ty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let raw_i16 = m.call(b, src, vec![]);
        let raw_h = m.cast(b, Cast::Bitcast, raw_i16, f16t);
        let wide = m.cast(b, Cast::FpExt, raw_h, f32t);
        let rt = m.cast(b, Cast::FpTrunc, wide, f16t);
        m.call(b, sink, vec![rt]);
        m.blocks[b].term = Some(Term::Ret);
        with_mesh_f16_intrinsic_sram(true, || m.optimise(ALL));
        let live = m.live();
        let sink_arg = m
            .insts
            .iter()
            .enumerate()
            .find_map(|(idx, inst)| match &inst.op {
                Op::Call(f, args) if live[idx] && m.funcs[*f as usize].name == "sink" => Some(args[0]),
                _ => None,
            })
            .expect("sink call");
        assert_ne!(sink_arg, raw_h, "must not bypass sNaN-quieting fptrunc(fpext(raw_bitcast))");
    }

    #[test]
    fn w6_opt_rejects_i64_lshr_16_in_fits_in_u16() {
        let mut m = Module::default();
        let void = m.void();
        let i64t = m.int(64);
        let src_ty = m.func_ty(i64t, vec![]);
        let src = m.function("src_i64", src_ty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let x = m.call(b, src, vec![]);
        let k16 = m.k(i64t, 64, 16);
        let shifted = m.bin(b, Bin::LShr, x, k16);
        m.blocks[b].term = Some(Term::Ret);
        assert!(!m.fits_in_u16(shifted), "i64 lshr 16 still has 48 bits and must not be u16-bounded");
    }

    #[test]
    fn w6_opt_leaves_pure_32bit_integer_pack_unpack_unchanged() {
        let build = || {
            let mut m = Module::default();
            let void = m.void();
            let i32t = m.int(32);
            let src_ty = m.func_ty(i32t, vec![]);
            let src = m.function("src_i32", src_ty, Some(Attr::NoUnwind), false);
            let sink_ty = m.func_ty(void, vec![i32t, i32t]);
            let sink = m.function("sink", sink_ty, Some(Attr::NoUnwind), false);
            let main_ty = m.func_ty(void, vec![]);
            m.function("main", main_ty, None, true);
            let b = m.new_block();
            let a = m.call(b, src, vec![]);
            let c = m.call(b, src, vec![]);
            let mask = m.i32(0xFFFF);
            let k16 = m.i32(16);
            let lo = m.bin(b, Bin::And, a, mask);
            let hi = m.bin(b, Bin::And, c, mask);
            let sh = m.bin(b, Bin::Shl, hi, k16);
            let packed = m.bin(b, Bin::Or, lo, sh);
            let out_lo = m.bin(b, Bin::And, packed, mask);
            let out_hi = m.bin(b, Bin::LShr, packed, k16);
            m.call(b, sink, vec![out_lo, out_hi]);
            m.blocks[b].term = Some(Term::Ret);
            m
        };
        let mut m_off = build();
        with_mesh_f16_intrinsic_sram(false, || m_off.optimise(ALL));
        let mut m_on = build();
        with_mesh_f16_intrinsic_sram(true, || m_on.optimise(ALL));
        assert_eq!(m_off.insts.len(), m_on.insts.len());
        assert_eq!(m_off.live(), m_on.live());
    }
}

#[cfg(test)]
mod cleanup_pass_split_tests {
    use super::*;
    use crate::emit::shader::{SLOT_SHIFTS, Shader};

    /// Builds a single-block compute shader containing:
    /// 1. An unsunk `t253` (`SLOT_SHIFTS`) shift load feeding `Select(in_heap, offset, shift)`
    ///    that `sink_t253_shifts()` would split into a 3-block diamond if invoked.
    /// 2. A foldable `Add(x, 0)` identity feeding the final `rawBufferStore`.
    /// 3. An unused pure `Add(x, 7)` dead instruction.
    fn build_t253_fold_dead_shader() -> (Shader, V, V) {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        s.wave_size = Some(32);
        s.user_data = 4;

        let e = s.entry;
        let i32t = s.t.i32;
        let ud = s.user_data_handle();
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let two = s.m.i32(2);
        let seven = s.m.i32(7);
        let iu = s.m.undef(i32t);
        let m1 = s.m.i8(1);
        let a4 = s.m.i32(4);

        let cb = s.op(e, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[ud, zero]);
        let raw_entry = s.m.extract(e, cb, 0);
        let payload = s.m.extract(e, cb, 1);

        let in_heap = s.m.cmp(e, super::super::pred::NE, raw_entry, zero);
        let c63 = s.m.i32(63);
        let clamped = s.op(e, "binary.i32", Attr::ReadNone, i32t, 40, &[payload, c63]);
        let byte_off = s.m.bin(e, Bin::Shl, clamped, two);
        let t253 = s.root_srv_handle(SLOT_SHIFTS);
        let res_i32 = s.m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let ld = s.op(e, "rawBufferLoad.i32", Attr::ReadOnly, res_i32, 139, &[t253, byte_off, iu, m1, a4]);
        let shift = s.m.extract(e, ld, 0);
        let chosen = s.m.select(e, in_heap, payload, shift);

        let foldable_add = s.m.bin(e, Bin::Add, chosen, zero);
        let dead_add = s.m.bin(e, Bin::Add, payload, seven);

        let uav = s.root_uav_handle(0);
        s.op(
            e,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, zero, iu, foldable_add, one, one, one, m1, a4],
        );
        s.m.terminate(e, Term::Ret);
        (s, foldable_add, dead_add)
    }

    #[test]
    fn optimise_cleanup_respects_zero_fold_dead_and_other_masks_without_sinking_t253() {
        crate::emit::with_t253_bypass(true, || {
                // 1. Mask 0: complete no-op; never sinks t253, folds, or drops dead.
                let (mut s0, fold0, dead0) = build_t253_fold_dead_shader();
                let before_body_len = s0.m.blocks[0].body.len();
                s0.m.optimise_cleanup(0);
                assert_eq!(s0.m.blocks.len(), 1, "mask 0 must not sink t253");
                assert_eq!(s0.m.blocks[0].body.len(), before_body_len);
                let V::Inst(f0) = fold0 else { panic!() };
                let V::Inst(d0) = dead0 else { panic!() };
                assert!(s0.m.blocks[0].body.contains(&f0));
                assert!(s0.m.blocks[0].body.contains(&d0));

                // 2. FOLD only: folds `Add(chosen, 0)` away from store operand, keeps dead_add in body, never sinks t253.
                let (mut sf, fold_f, dead_f) = build_t253_fold_dead_shader();
                sf.m.optimise_cleanup(FOLD);
                assert_eq!(sf.m.blocks.len(), 1, "FOLD-only cleanup must not sink t253");
                let V::Inst(df) = dead_f else { panic!() };
                assert!(sf.m.blocks[0].body.contains(&df), "FOLD-only must not run DEAD");
                let store_op = &sf.m.insts[*sf.m.blocks[0].body.last().unwrap() as usize].op;
                let Op::Call(_, store_args) = store_op else { panic!() };
                assert_ne!(store_args[4], fold_f, "FOLD-only must replace Add(chosen, 0) in store");

                // 3. DEAD only: removes dead_add, keeps Add(chosen, 0), never sinks t253.
                let (mut sd, fold_d, dead_d) = build_t253_fold_dead_shader();
                sd.m.optimise_cleanup(DEAD);
                assert_eq!(sd.m.blocks.len(), 1, "DEAD-only cleanup must not sink t253");
                let V::Inst(dd) = dead_d else { panic!() };
                assert!(!sd.m.blocks[0].body.contains(&dd), "DEAD-only must drop dead_add");
                let store_op = &sd.m.insts[*sd.m.blocks[0].body.last().unwrap() as usize].op;
                let Op::Call(_, store_args) = store_op else { panic!() };
                assert_eq!(store_args[4], fold_d, "DEAD-only must not fold Add(chosen, 0)");

                // 4. Non-zero mask containing neither DEAD nor FOLD (REUSE | FACTS): complete no-op, never sinks t253.
                let (mut sr, _, _) = build_t253_fold_dead_shader();
                let before_len = sr.m.blocks[0].body.len();
                sr.m.optimise_cleanup(REUSE | FACTS);
                assert_eq!(sr.m.blocks.len(), 1, "REUSE|FACTS cleanup must not sink t253");
                assert_eq!(sr.m.blocks[0].body.len(), before_len);

                // Contrast: full `optimise(REUSE)` DOES sink t253 into a multi-block diamond!
                sr.m.optimise(REUSE);
                assert!(sr.m.blocks.len() >= 3, "full optimise() must run structural t253 sink");
        });
    }
}

#[cfg(test)]
mod fold_ident_tests {
    use super::*;

    struct Harness {
        m: Module,
        b: usize,
        src: V,
        sink: V,
        i1t: Ty,
        i32t: Ty,
        f32t: Ty,
    }

    fn harness() -> Harness {
        let mut m = Module::default();
        let void = m.void();
        let i1t = m.int(1);
        let i32t = m.int(32);
        let f32t = m.float();
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let src_ty = m.func_ty(i32t, vec![i32t]);
        m.ptr(src_ty);
        let src = m.function("dx.op.bufferLoad.i32", src_ty, Some(Attr::ReadOnly), false);
        let sink_ty = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(sink_ty);
        let sink = m.function("dx.op.bufferStore.i32", sink_ty, Some(Attr::NoUnwind), false);
        let b = m.new_block();
        Harness { m, b, src, sink, i1t, i32t, f32t }
    }

    fn sink_args(m: &Module, b: usize) -> Vec<V> {
        m.blocks[b]
            .body
            .iter()
            .filter_map(|&id| match &m.insts[id as usize].op {
                Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.bufferStore.i32" => {
                    Some(args[1])
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn fold_ident_bit_512_is_wired_in_module_and_all_without_colliding_with_finite_mul() {
        assert_eq!(FINITE_MUL, 256);
        assert_eq!(FOLD_IDENT, 512);
        assert_ne!(MODULE & FOLD_IDENT, 0);
        assert_ne!(ALL & FOLD_IDENT, 0);
        assert_eq!(MODULE & FINITE_MUL, 0);
        assert_eq!(ALL & FINITE_MUL, 0);
    }

    #[test]
    fn fold_ident_exact_integer_identities_reassociation_shifts_select_and_eq_ne_gvn() {
        let build = || {
            let mut h = harness();
            let k0 = h.m.i32(0);
            let k1 = h.m.i32(1);
            let k2 = h.m.i32(2);
            let k3 = h.m.i32(3);
            let k4 = h.m.i32(4);
            let k5 = h.m.i32(5);
            let k8 = h.m.i32(8);
            let km4 = h.m.i32((-4i32) as u32);
            let x = h.m.call(h.b, h.src, vec![k1]);
            let y = h.m.call(h.b, h.src, vec![k2]);

            // 1. Self-cancellation: `x - x -> 0`, `x ^ x -> 0`, and `0 << y -> 0`.
            let sub_self = h.m.bin(h.b, Bin::Sub, x, x);
            let xor_self = h.m.bin(h.b, Bin::Xor, x, x);
            let shl_zero = h.m.bin(h.b, Bin::Shl, k0, y);
            let z_mix = h.m.bin(h.b, Bin::Or, sub_self, xor_self);
            let z_all = h.m.bin(h.b, Bin::Or, z_mix, shl_zero);
            h.m.call(h.b, h.sink, vec![k0, z_all]);

            // 2. Wrapping constant reassociation: `(x + 4) + 8 -> x + 12`,
            //    `(-4) + (4 + x) -> x`, `(x * 3) * 5 -> x * 15`, `(x ^ 5) ^ 5 -> x`.
            let a1 = h.m.bin(h.b, Bin::Add, x, k4);
            let a2 = h.m.bin(h.b, Bin::Add, a1, k8);
            h.m.call(h.b, h.sink, vec![k1, a2]);

            let c1 = h.m.bin(h.b, Bin::Add, k4, x);
            let c2 = h.m.bin(h.b, Bin::Add, km4, c1);
            h.m.call(h.b, h.sink, vec![k2, c2]);

            let m1 = h.m.bin(h.b, Bin::Mul, x, k3);
            let m2 = h.m.bin(h.b, Bin::Mul, k5, m1);
            h.m.call(h.b, h.sink, vec![k3, m2]);

            let xr1 = h.m.bin(h.b, Bin::Xor, x, k5);
            let xr2 = h.m.bin(h.b, Bin::Xor, xr1, k5);
            h.m.call(h.b, h.sink, vec![k4, xr2]);

            // 3. Chained same-direction shift collapse:
            //    `(x << 3) << 5 -> x << 8`, `(x >>_u 20) >>_u 20 -> 0`, `(x >>_s 3) >>_s 5 -> x >>_s 8`.
            let k20 = h.m.i32(20);
            let sh1 = h.m.bin(h.b, Bin::Shl, x, k3);
            let sh2 = h.m.bin(h.b, Bin::Shl, sh1, k5);
            h.m.call(h.b, h.sink, vec![k5, sh2]);

            let lsh1 = h.m.bin(h.b, Bin::LShr, x, k20);
            let lsh2 = h.m.bin(h.b, Bin::LShr, lsh1, k20);
            h.m.call(h.b, h.sink, vec![k8, lsh2]);

            let ash1 = h.m.bin(h.b, Bin::AShr, x, k3);
            let ash2 = h.m.bin(h.b, Bin::AShr, ash1, k5);
            let k9 = h.m.i32(9);
            h.m.call(h.b, h.sink, vec![k9, ash2]);

            // 4. `(c ^ 1)` select flip + `select(c, nonzero, 0) != 0 -> c` + commutative `EQ`/`NE` GVN.
            let eq_xy = h.m.cmp(h.b, pred::EQ, x, y);
            let eq_yx = h.m.cmp(h.b, pred::EQ, y, x);
            let ne_xy = h.m.cmp(h.b, pred::NE, x, y);
            let ne_yx = h.m.cmp(h.b, pred::NE, y, x);
            let cnd = h.m.select(h.b, eq_yx, k5, k0);
            let tested = h.m.cmp(h.b, pred::NE, cnd, k0);
            let bt = h.m.bool(true);
            let inv = h.m.bin(h.b, Bin::Xor, tested, bt);
            let flipped = h.m.select(h.b, inv, y, x);
            let both_ne = h.m.bin(h.b, Bin::Xor, ne_xy, ne_yx);
            let both_ne_z = h.m.cast(h.b, Cast::ZExt, both_ne, h.i32t);
            let out_sel = h.m.bin(h.b, Bin::Add, flipped, both_ne_z);
            let k10 = h.m.i32(10);
            h.m.call(h.b, h.sink, vec![k10, out_sel]);
            let _ = eq_xy;

            h.m.terminate(h.b, Term::Ret);
            (h, x, y, eq_xy)
        };

        // Without FOLD_IDENT (`ALL & !FOLD_IDENT`), `x - x`, `(x + 4) + 8`, `(c ^ 1)` select, and `y == x` stay uncollapsed.
        let (mut h_off, x_off, _, _) = build();
        h_off.m.optimise(ALL & !FOLD_IDENT);
        let args_off = sink_args(&h_off.m, h_off.b);
        assert_ne!(h_off.m.int_k(args_off[0]), Some((32, 0)), "x - x must not fold when FOLD_IDENT is off");
        assert_ne!(args_off[2], x_off, "(-4) + (4 + x) must not collapse when FOLD_IDENT is off");

        // With FOLD_IDENT (`ALL`), every exact integer identity collapses cleanly.
        let (mut h_on, x, y, eq_xy) = build();
        h_on.m.optimise(ALL);
        let args = sink_args(&h_on.m, h_on.b);
        assert_eq!(h_on.m.int_k(args[0]), Some((32, 0)), "x - x | x ^ x | (0 << y) -> 0");
        let V::Inst(add12) = args[1] else { panic!("expected Add(x, 12)") };
        assert!(matches!(h_on.m.insts[add12 as usize].op, Op::Bin(Bin::Add, a, k) if a == x && h_on.m.int_k(k) == Some((32, 12))));
        assert_eq!(args[2], x, "(-4) + (4 + x) -> x");
        let V::Inst(mul15) = args[3] else { panic!("expected Mul(x, 15)") };
        assert!(matches!(h_on.m.insts[mul15 as usize].op, Op::Bin(Bin::Mul, a, k) if a == x && h_on.m.int_k(k) == Some((32, 15))));
        assert_eq!(args[4], x, "(x ^ 5) ^ 5 -> x");
        let V::Inst(sh8) = args[5] else { panic!("expected Shl(x, 8)") };
        assert!(matches!(h_on.m.insts[sh8 as usize].op, Op::Bin(Bin::Shl, a, k) if a == x && h_on.m.int_k(k) == Some((32, 8))));
        assert_eq!(h_on.m.int_k(args[6]), Some((32, 0)), "(x >>_u 20) >>_u 20 -> 0");
        let V::Inst(ash8) = args[7] else { panic!("expected AShr(x, 8)") };
        assert!(matches!(h_on.m.insts[ash8 as usize].op, Op::Bin(Bin::AShr, a, k) if a == x && h_on.m.int_k(k) == Some((32, 8))));
        // `ne_xy ^ ne_yx` folds to 0 via commutative NE GVN + `a ^ a -> 0`, and `select(inv, y, x)` flips to `select(eq_xy, x, y)`!
        let V::Inst(sel_final) = args[8] else { panic!("expected Select(eq_xy, x, y)") };
        assert!(matches!(h_on.m.insts[sel_final as usize].op, Op::Select(c, t, f) if c == eq_xy && t == x && f == y));
    }

    #[test]
    fn fold_ident_preserves_non_equivalent_edge_cases_untouched() {
        let mut h = harness();
        let k0 = h.m.i32(0);
        let k1 = h.m.i32(1);
        let k2 = h.m.i32(2);
        let k4 = h.m.i32(4);
        let k20 = h.m.i32(20);
        let k32 = h.m.i32(32);
        let x = h.m.call(h.b, h.src, vec![k1]);
        let y = h.m.call(h.b, h.src, vec![k2]);

        // 1. Out-of-range shift counts (`>= 32`) must NEVER collapse or fold to 0.
        let s_oob_inner = h.m.bin(h.b, Bin::Shl, x, k32);
        let s_oob_1 = h.m.bin(h.b, Bin::Shl, s_oob_inner, k1);
        let s_oob_2_in = h.m.bin(h.b, Bin::LShr, x, k1);
        let s_oob_2 = h.m.bin(h.b, Bin::LShr, s_oob_2_in, k32);
        h.m.call(h.b, h.sink, vec![k0, s_oob_1]);
        h.m.call(h.b, h.sink, vec![k1, s_oob_2]);

        // 2. Signed `AShr` with `k1 + k2 >= 32` (`20 + 20 = 40`) must NOT fold to 0
        //    (negative inputs yield `-1`, unlike unsigned `LShr`!).
        let ash_20 = h.m.bin(h.b, Bin::AShr, x, k20);
        let ash_40 = h.m.bin(h.b, Bin::AShr, ash_20, k20);
        h.m.call(h.b, h.sink, vec![k2, ash_40]);

        // 3. Mixed shift directions / signedness (`AShr` then `LShr`, `Shl` then `LShr`) must NOT collapse.
        let mix_a = h.m.bin(h.b, Bin::AShr, x, k4);
        let mix_al = h.m.bin(h.b, Bin::LShr, mix_a, k4);
        let mix_s = h.m.bin(h.b, Bin::Shl, x, k4);
        let mix_sl = h.m.bin(h.b, Bin::LShr, mix_s, k4);
        let k3 = h.m.i32(3);
        h.m.call(h.b, h.sink, vec![k3, mix_al]);
        h.m.call(h.b, h.sink, vec![k4, mix_sl]);

        // 4. Non-commutative relational comparisons (`x <_u y` vs `y <_u x`, `x <_s y` vs `y <_s x`)
        //    must NOT be treated as identical by GVN!
        let ult_xy = h.m.cmp(h.b, pred::IULT, x, y);
        let ult_yx = h.m.cmp(h.b, pred::IULT, y, x);
        let slt_xy = h.m.cmp(h.b, pred::SLT, x, y);
        let slt_yx = h.m.cmp(h.b, pred::SLT, y, x);
        let diff_u = h.m.bin(h.b, Bin::Xor, ult_xy, ult_yx);
        let diff_s = h.m.bin(h.b, Bin::Xor, slt_xy, slt_yx);
        let diff_us = h.m.bin(h.b, Bin::Or, diff_u, diff_s);
        let diff_z = h.m.cast(h.b, Cast::ZExt, diff_us, h.i32t);
        let k5 = h.m.i32(5);
        h.m.call(h.b, h.sink, vec![k5, diff_z]);

        // 5. Float `xf - xf` must NOT fold to `0.0` (`NaN - NaN = NaN`, `-0.0` rules).
        let xf = h.m.cast(h.b, Cast::Bitcast, x, h.f32t);
        let fsub = h.m.bin(h.b, Bin::Sub, xf, xf);
        let fsub_i = h.m.cast(h.b, Cast::Bitcast, fsub, h.i32t);
        let k6 = h.m.i32(6);
        h.m.call(h.b, h.sink, vec![k6, fsub_i]);
        let _ = h.i1t;

        h.m.terminate(h.b, Term::Ret);
        h.m.optimise(ALL);

        let args = sink_args(&h.m, h.b);
        assert_eq!(args[0], s_oob_1, "(x << 32) << 1 must remain unchanged");
        assert_eq!(args[1], s_oob_2, "(x >>_u 1) >>_u 32 must remain unchanged");
        assert_eq!(args[2], ash_40, "(x >>_s 20) >>_s 20 must NOT fold to 0");
        assert_eq!(args[3], mix_al, "(x >>_s 4) >>_u 4 must remain unchanged");
        assert_eq!(args[4], mix_sl, "(x << 4) >>_u 4 must remain unchanged");
        assert_ne!(h.m.int_k(args[5]), Some((32, 0)), "x < y and y < x must not collide in GVN");
        assert_eq!(args[6], fsub_i, "float xf - xf must remain unchanged");
    }

    #[test]
    fn fold_ident_exhaustive_truth_check_on_small_widths() {
        // Exhaustively verify wrapping 8-bit integer equivalence across all 256 inputs
        // for `(x op k1) op k2 == x op ((k1 op k2) & 0xff)` and chained shifts.
        for x in 0u8..=255 {
            assert_eq!(x.wrapping_sub(x), 0);
            assert_eq!(x ^ x, 0);
            for (k1, k2) in [(0u8, 0u8), (1, 255), (37, 219), (128, 128), (17, 23)] {
                assert_eq!(x.wrapping_add(k1).wrapping_add(k2), x.wrapping_add(k1.wrapping_add(k2)));
                assert_eq!(x.wrapping_mul(k1).wrapping_mul(k2), x.wrapping_mul(k1.wrapping_mul(k2)));
                assert_eq!((x & k1) & k2, x & (k1 & k2));
                assert_eq!((x | k1) | k2, x | (k1 | k2));
                assert_eq!((x ^ k1) ^ k2, x ^ (k1 ^ k2));
            }
            for s1 in 0u32..8 {
                for s2 in 0u32..8 {
                    let shl = (x << s1) << s2;
                    let lshr = (x >> s1) >> s2;
                    let ashr = ((x as i8) >> s1) >> s2;
                    if s1 + s2 < 8 {
                        assert_eq!(shl, x << (s1 + s2));
                        assert_eq!(lshr, x >> (s1 + s2));
                        assert_eq!(ashr, (x as i8) >> (s1 + s2));
                    } else {
                        assert_eq!(shl, 0);
                        assert_eq!(lshr, 0);
                    }
                }
            }
        }
    }

    #[test]
    fn fold_ident_oracle_corpus_digest_probe() {
        let Some(root) = std::env::var_os("LARP_ORACLE_DIR").map(std::path::PathBuf::from) else {
            return;
        };
        crate::emit::set_host_max_wave(32);
        crate::emit::set_view_heap_limit(999999);
        crate::emit::set_view_title_limit(606782);
        for (sub, ext) in [("shaders", "bin"), ("mesh-shaders", "dxbc")] {
            let dir = root.join(sub);
            if !dir.exists() {
                continue;
            }
            let mut entries: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == ext))
                .collect();
            entries.sort();
            for path in entries {
                let name = path.file_name().unwrap().to_string_lossy();
                let bytes = std::fs::read(&path).unwrap();
                if let Ok(out) = crate::emit::translate(&bytes) {
                    let hash = blake3::hash(&out.dxil).to_hex();
                    println!("ORACLE_DXIL\t{sub}/{name}\t{}\t{hash}", out.dxil.len());
                } else {
                    println!("ORACLE_SKIP\t{sub}/{name}");
                }
            }
        }
    }
}

#[cfg(test)]
mod pr3883_float_phi_tests {
    use super::*;
    use crate::emit::{w10_pr3883_enabled, with_w10_pr3883};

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

    fn build_loop_shader() -> (crate::emit::shader::Shader, u32) {
        let mut s = crate::emit::shader::Shader::new(false);
        s.threads = Some([1, 1, 1]);
        s.user_data = 1;
        let ud = s.user_data_handle();
        let (e, si32, sf32) = (s.entry, s.t.i32, s.t.f32);
        let cbuf_ret = s.m.named_struct("dx.types.CBufRet.f32", vec![sf32; 4]);
        let (sk0, sk1, sk4) = (s.m.i32(0), s.m.i32(1), s.m.i32(4));
        let seed_cb = s.op(e, "cbufferLoadLegacy.f32", Attr::ReadOnly, cbuf_ret, 59, &[ud, sk0]);
        let seed_f = s.m.extract(e, seed_cb, 0);
        let seed_f_i = s.m.cast(e, Cast::Bitcast, seed_f, si32);
        let head_b = s.m.new_block();
        let exit_b = s.m.new_block();
        s.m.terminate(e, Term::Br(head_b));
        let i_phi = s.m.phi(head_b, si32);
        let acc_i_phi = s.m.phi(head_b, si32);
        let acc_f = s.m.cast(head_b, Cast::Bitcast, acc_i_phi, sf32);
        let half_f = s.m.f32(0.5f32.to_bits());
        let acc_next_f = s.m.bin(head_b, Bin::Add, acc_f, half_f);
        let acc_next_i = s.m.cast(head_b, Cast::Bitcast, acc_next_f, si32);
        let i_next = s.m.bin(head_b, Bin::Add, i_phi, sk1);
        let cont = s.m.cmp(head_b, pred::IULT, i_next, sk4);
        s.m.terminate(head_b, Term::CondBr(cont, head_b, exit_b));
        s.m.set_phi(i_phi, vec![(sk0, e), (i_next, head_b)]);
        s.m.set_phi(acc_i_phi, vec![(seed_f_i, e), (acc_next_i, head_b)]);
        let final_f = s.m.cast(exit_b, Cast::Bitcast, acc_i_phi, sf32);
        let uav = s.heap_handle(exit_b, sk0, false, false, (11 | 0x1000, 0));
        let undef_f = s.m.undef(sf32);
        let undef = s.m.undef(si32);
        let mask1 = s.m.i8(1);
        s.op(
            exit_b,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, sk0, undef, final_f, undef_f, undef_f, undef_f, mask1, sk4],
        );
        s.m.terminate(exit_b, Term::Ret);
        let V::Inst(acc_phi_id) = acc_i_phi else { unreachable!() };
        (s, acc_phi_id)
    }

    #[test]
    fn w10_pr3883_default_off_is_bit_identical_and_on_retypes_cleanly() {
        assert!(!w10_pr3883_enabled(), "W10-PR3883 must default OFF");

        let (mut s_def, phi_def) = build_loop_shader();
        s_def.m.optimise(ALL);
        assert_eq!(s_def.m.insts[phi_def as usize].ty, s_def.t.i32, "default OFF keeps i32 phi");
        let dxil_def = s_def.finish();

        let (mut s_off, phi_off) = build_loop_shader();
        with_w10_pr3883(false, || s_off.m.optimise(ALL));
        assert_eq!(s_off.m.insts[phi_off as usize].ty, s_off.t.i32);
        let dxil_off = with_w10_pr3883(false, || s_off.finish());
        assert_eq!(dxil_def, dxil_off, "default must match explicit W10-PR3883=false byte-for-byte");

        let (mut s_on, phi_on) = build_loop_shader();
        with_w10_pr3883(true, || s_on.m.optimise(ALL));
        assert_eq!(s_on.m.insts[phi_on as usize].ty, s_on.t.f32, "ON retypes loop phi to f32");
        let dxil_on = with_w10_pr3883(true, || s_on.finish());
        assert_ne!(dxil_on, dxil_off, "retyped f32 loop phi must drop bitcasts");
    }

    #[test]
    fn retype_float_phis_eliminates_loop_bitcasts_preserves_bits_and_rejects_snans() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1, k_nzero, k_denorm, k_nan) = (
            k.m.i32(0),
            k.m.i32(1),
            k.m.i32(0x8000_0000),
            k.m.i32(0x0000_0001),
            k.m.i32(0x7fc0_0001),
        );
        let init_bits = k.m.call(k.b, k.reads, vec![k0, k0]);
        let pick_nan = k.m.cmp(k.b, pred::EQ, init_bits, k0);
        let pick_denorm = k.m.cmp(k.b, pred::EQ, init_bits, k1);
        let (br_nan, br_other, br_denorm, br_nzero, head, exit) = (
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
        );
        k.m.terminate(k.b, Term::CondBr(pick_nan, br_nan, br_other));
        k.m.terminate(br_other, Term::CondBr(pick_denorm, br_denorm, br_nzero));
        k.m.terminate(br_nan, Term::Br(head));
        k.m.terminate(br_denorm, Term::Br(head));
        k.m.terminate(br_nzero, Term::Br(head));

        let idx = k.m.phi(head, i32t);
        let f_phi = k.m.phi(head, i32t);
        let f_val = k.m.cast(head, Cast::Bitcast, f_phi, f32t);
        let one_f = k.m.f32(1.0f32.to_bits());
        let f_next = k.m.bin(head, Bin::Add, f_val, one_f);
        let f_next_i = k.m.cast(head, Cast::Bitcast, f_next, i32t);
        let next_idx = k.m.bin(head, Bin::Add, idx, k1);
        let more = k.m.cmp(head, pred::IULT, next_idx, k1);
        k.m.terminate(head, Term::CondBr(more, head, exit));
        k.m.set_phi(idx, vec![(k0, br_nan), (k0, br_denorm), (k0, br_nzero), (next_idx, head)]);
        k.m.set_phi(
            f_phi,
            vec![(k_nan, br_nan), (k_denorm, br_denorm), (k_nzero, br_nzero), (f_next_i, head)],
        );

        let f_exit = k.m.cast(exit, Cast::Bitcast, f_phi, f32t);
        let f_exit_scaled = k.m.bin(exit, Bin::Add, f_exit, one_f);
        let f_exit_int = k.m.cast(exit, Cast::FpToSi, f_exit_scaled, i32t);
        let out_mix = k.m.bin(exit, Bin::Add, f_exit_int, idx);
        k.m.call(exit, k.writes, vec![k0, out_mix]);
        k.m.terminate(exit, Term::Ret);

        with_w10_pr3883(true, || k.m.optimise(FOLD | DEAD));
        let V::Inst(idx_id) = idx else { unreachable!() };
        let V::Inst(f_phi_id) = f_phi else { unreachable!() };
        assert_eq!(k.m.insts[idx_id as usize].ty, i32t);
        assert_eq!(k.m.insts[f_phi_id as usize].ty, f32t);
        let Op::Phi(inc) = &k.m.insts[f_phi_id as usize].op else { panic!() };
        let has_bits = |bits: u32| {
            inc.iter().any(|&(v, _)| match v {
                V::Const(c) => matches!(k.m.consts[c as usize].1, Const::Float(b) if b == bits),
                _ => false,
            })
        };
        assert!(has_bits(0x7fc0_0001));
        assert!(has_bits(0x0000_0001));
        assert!(has_bits(0x8000_0000));
        assert!(inc.iter().any(|&(v, _)| v == f_next));

        // Positive/negative/max-payload sNaNs must remain i32 PHIs while Inf/qNaN/-denorm retype.
        let mut k2 = kit();
        let (i32t, f32t) = (k2.m.int(32), k2.m.float());
        let (k0, k1, one_f) = (k2.m.i32(0), k2.m.i32(1), k2.m.f32(1.0f32.to_bits()));
        let (k_psnan, k_nsnan, k_msnan, k_qnan, k_ninf) = (
            k2.m.i32(0x7f80_0001),
            k2.m.i32(0xff80_0001),
            k2.m.i32(0x7fbf_ffff),
            k2.m.i32(0xffc0_0001),
            k2.m.i32(0xff80_0000),
        );
        let sel = k2.m.call(k2.b, k2.reads, vec![k0, k0]);
        let c1 = k2.m.cmp(k2.b, pred::EQ, sel, k0);
        let (b1, b2, head2, exit2) = (
            k2.m.new_block(),
            k2.m.new_block(),
            k2.m.new_block(),
            k2.m.new_block(),
        );
        k2.m.terminate(k2.b, Term::CondBr(c1, b1, b2));
        k2.m.terminate(b1, Term::Br(head2));
        k2.m.terminate(b2, Term::Br(head2));
        let idx2 = k2.m.phi(head2, i32t);
        let next_idx2 = k2.m.bin(head2, Bin::Add, idx2, k1);
        let more2 = k2.m.cmp(head2, pred::IULT, next_idx2, k1);
        k2.m.set_phi(idx2, vec![(k0, b1), (k0, b2), (next_idx2, head2)]);
        let make_phi = |m: &mut Module, a: V, b: V| {
            let p = m.phi(head2, i32t);
            let pf = m.cast(head2, Cast::Bitcast, p, f32t);
            let nf = m.bin(head2, Bin::Add, pf, one_f);
            let ni = m.cast(head2, Cast::Bitcast, nf, i32t);
            m.set_phi(p, vec![(a, b1), (b, b2), (ni, head2)]);
            (p, m.cast(exit2, Cast::Bitcast, p, f32t))
        };
        let (p_ps, u_ps) = make_phi(&mut k2.m, k_psnan, k_ninf);
        let (p_ns, u_ns) = make_phi(&mut k2.m, k_nsnan, k_ninf);
        let (p_ms, u_ms) = make_phi(&mut k2.m, k_msnan, k_ninf);
        let (p_ok, u_ok) = make_phi(&mut k2.m, k_qnan, k_ninf);
        k2.m.terminate(head2, Term::CondBr(more2, head2, exit2));
        let s1 = k2.m.bin(exit2, Bin::Add, u_ps, u_ns);
        let s2 = k2.m.bin(exit2, Bin::Add, u_ms, u_ok);
        let sum = k2.m.bin(exit2, Bin::Add, s1, s2);
        let out_i = k2.m.cast(exit2, Cast::Bitcast, sum, i32t);
        k2.m.call(exit2, k2.writes, vec![k0, out_i]);
        k2.m.terminate(exit2, Term::Ret);
        with_w10_pr3883(true, || k2.m.optimise(FOLD | DEAD));
        assert_eq!(k2.m.type_of(p_ps), i32t);
        assert_eq!(k2.m.type_of(p_ns), i32t);
        assert_eq!(k2.m.type_of(p_ms), i32t);
        assert_eq!(k2.m.type_of(p_ok), f32t);
        k2.m.write();
    }

    #[test]
    fn retype_float_phis_cyclic_pruning_swapped_headers_and_bitcast_select() {
        // 1. Cyclic unretyped i32 consumer PHI prunes upstream candidates cleanly.
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let init_bits = k.m.call(k.b, k.reads, vec![k0, k0]);
        let init_f = k.m.cast(k.b, Cast::Bitcast, init_bits, f32t);
        let init_i = k.m.cast(k.b, Cast::Bitcast, init_f, i32t);
        let (loop1, loop2, exit) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::Br(loop1));
        let idx = k.m.phi(loop1, i32t);
        let p = k.m.phi(loop1, i32t);
        let s = k.m.phi(loop1, i32t);
        let p_f = k.m.cast(loop1, Cast::Bitcast, p, f32t);
        let one_f = k.m.f32(1.0f32.to_bits());
        let p_next_f = k.m.bin(loop1, Bin::Add, p_f, one_f);
        let p_next_i = k.m.cast(loop1, Cast::Bitcast, p_next_f, i32t);
        let next_idx = k.m.bin(loop1, Bin::Add, idx, k1);
        let more1 = k.m.cmp(loop1, pred::IULT, next_idx, k1);
        k.m.terminate(loop1, Term::CondBr(more1, loop1, loop2));
        k.m.set_phi(idx, vec![(k0, k.b), (next_idx, loop1)]);
        k.m.set_phi(p, vec![(init_i, k.b), (p_next_i, loop1)]);
        k.m.set_phi(s, vec![(init_i, k.b), (p, loop1)]);
        let q = k.m.phi(loop2, i32t);
        let more2 = k.m.cmp(loop2, pred::IULT, init_bits, k1);
        k.m.set_phi(q, vec![(p, loop1), (q, loop2)]);
        k.m.terminate(loop2, Term::CondBr(more2, loop2, exit));
        let p_out = k.m.cast(exit, Cast::Bitcast, p, f32t);
        let s_out = k.m.cast(exit, Cast::Bitcast, s, f32t);
        let sum_f = k.m.bin(exit, Bin::Add, p_out, s_out);
        let sum_i = k.m.cast(exit, Cast::FpToSi, sum_f, i32t);
        k.m.call(exit, k.writes, vec![k0, sum_i]);
        k.m.terminate(exit, Term::Ret);
        assert!(!k.m.retype_float_phis());
        for phi_v in [p, s, q] {
            assert_eq!(k.m.type_of(phi_v), i32t);
        }
        k.m.write();

        // 2. `bitcast(select(c, bc(fa), undef_i)) -> select(c, fa, undef_f)` when ON,
        //    and sNaN second arm refuses fold without leaking constants.
        let mut ks = kit();
        let (i32t, f32t) = (ks.m.int(32), ks.m.float());
        let k0 = ks.m.i32(0);
        let r = ks.m.call(ks.b, ks.reads, vec![k0, k0]);
        let cond = ks.m.cmp(ks.b, pred::NE, r, k0);
        let fa = ks.m.cast(ks.b, Cast::SiToFp, r, f32t);
        let bc_fa = ks.m.cast(ks.b, Cast::Bitcast, fa, i32t);
        let undef_i = ks.m.undef(i32t);
        let sel = ks.m.select(ks.b, cond, bc_fa, undef_i);
        let bc_sel = ks.m.cast(ks.b, Cast::Bitcast, sel, f32t);
        let out_i = ks.m.cast(ks.b, Cast::FpToSi, bc_sel, i32t);
        ks.m.call(ks.b, ks.writes, vec![k0, out_i]);
        ks.m.terminate(ks.b, Term::Ret);
        let V::Inst(sel_id) = bc_sel else { unreachable!() };
        with_w10_pr3883(true, || ks.m.optimise(FOLD | DEAD));
        assert!(matches!(
            ks.m.insts[sel_id as usize].op,
            Op::Select(c, a, b) if c == cond && a == fa && matches!(b, V::Const(ci) if ks.m.consts[ci as usize] == (f32t, Const::Undef))
        ));

        let mut k_leak = kit();
        let (i32t, f32t) = (k_leak.m.int(32), k_leak.m.float());
        let (k0, k_one_bits, k_snan) = (
            k_leak.m.i32(0),
            k_leak.m.i32(0x3f80_0000),
            k_leak.m.i32(0x7f80_0001),
        );
        let r = k_leak.m.call(k_leak.b, k_leak.reads, vec![k0, k0]);
        let cond = k_leak.m.cmp(k_leak.b, pred::NE, r, k0);
        let sel = k_leak.m.select(k_leak.b, cond, k_one_bits, k_snan);
        let bc_sel = k_leak.m.cast(k_leak.b, Cast::Bitcast, sel, f32t);
        let out_i = k_leak.m.cast(k_leak.b, Cast::FpToSi, bc_sel, i32t);
        k_leak.m.call(k_leak.b, k_leak.writes, vec![k0, out_i]);
        k_leak.m.terminate(k_leak.b, Term::Ret);
        let consts_before = k_leak.m.consts.len();
        let mut changed = false;
        let V::Inst(bc_id) = bc_sel else { unreachable!() };
        with_w10_pr3883(true, || {
            assert_eq!(k_leak.m.simplify(bc_id, &mut changed), None);
        });
        assert!(!changed);
        assert_eq!(k_leak.m.consts.len(), consts_before);
    }
}

#[cfg(test)]
mod pr3510_tests {
    use super::*;
    use crate::emit::shader::Shader;
    use crate::emit::{
        w10_pr3510_enabled, with_load_vectorize_align, with_w10_pr3510,
    };

    fn count_calls(m: &Module, prefix: &str) -> Vec<u32> {
        let mut out = Vec::new();
        for blk in &m.blocks {
            for &id in &blk.body {
                if let Op::Call(f, _) = m.insts[id as usize].op
                    && m.funcs[f as usize].name.starts_with(prefix)
                {
                    out.push(id);
                }
            }
        }
        out
    }

    #[test]
    fn w10_pr3510_default_off_is_bit_identical_and_umin_slot_shifts_elides_when_on() {
        assert!(!w10_pr3510_enabled(), "W10-PR3510 must default OFF");

        let build_shader = || {
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let b = s.entry;
            let zero = s.m.i32(0);
            let tid = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[zero]);
            let sh_h = s.root_srv_handle(SLOT_SHIFTS);
            let u = s.m.undef(s.t.i32);
            let m1 = s.m.i8(1);
            let al4 = s.m.i32(4);
            let sh_ld = s.op(
                b,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[sh_h, zero, u, m1, al4],
            );
            let sh_f = s.m.extract(b, sh_ld, 0);
            let sh = s.m.cast(b, Cast::Bitcast, sh_f, s.t.i32);
            let b0 = s.m.i32(0x7FFF_FFB0);
            let clamped = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[tid, b0]);
            let biased = s.m.bin(b, Bin::Add, clamped, sh);
            let b1 = s.m.i32(0x7FFF_FFC0);
            let outer = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[biased, b1]);
            let uav = s.root_uav_handle(0);
            let ui = s.m.undef(s.t.i32);
            s.op(
                b,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                s.t.void,
                140,
                &[uav, zero, u, outer, ui, ui, ui, m1, al4],
            );
            s.m.terminate(b, Term::Ret);
            s
        };

        let mut s_def = build_shader();
        s_def.m.optimise(ALL);
        let dxil_def = s_def.finish();

        let mut s_off = build_shader();
        with_w10_pr3510(false, || s_off.m.optimise(ALL));
        let umins_off: Vec<_> = count_calls(&s_off.m, "dx.op.binary.i32")
            .into_iter()
            .filter(|&id| {
                matches!(&s_off.m.insts[id as usize].op, Op::Call(_, args) if s_off.m.int_k(args[0]) == Some((32, 40)))
            })
            .collect();
        assert_eq!(umins_off.len(), 2, "when OFF (with BITS on), inner + outer UMins remain");
        let dxil_off = with_w10_pr3510(false, || s_off.finish());
        assert_eq!(dxil_def, dxil_off, "default must match explicit W10-PR3510=false");

        let mut s_on = build_shader();
        with_w10_pr3510(true, || s_on.m.optimise(ALL));
        let umins_on: Vec<_> = count_calls(&s_on.m, "dx.op.binary.i32")
            .into_iter()
            .filter(|&id| {
                matches!(&s_on.m.insts[id as usize].op, Op::Call(_, args) if s_on.m.int_k(args[0]) == Some((32, 40)))
            })
            .collect();
        assert_eq!(umins_on.len(), 1, "when ON, outer + zero UMins elide leaving inner clamp");
    }

    #[test]
    fn pr3510_const_table_load_disjoint_lds_forwarding_and_float_neg_unary_bits() {
        with_w10_pr3510(true, || {
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let b = s.entry;
            let zero = s.m.i32(0);
            let four = s.m.i32(4);
            let tid = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[zero]);
            let uav = s.root_uav_handle(0);
            let srv = s.root_srv_handle(1);
            let u = s.m.undef(s.t.i32);
            let m4 = s.m.i8(15);
            let m1 = s.m.i8(1);
            let al4 = s.m.i32(4);

            // 1. Constant global table load -> folds directly to 0x1234_5678.
            let arr_ty = s.m.array(4, s.t.i32);
            let vals = [s.m.i32(10), s.m.i32(20), s.m.i32(0x1234_5678), s.m.i32(40)];
            let agg = s.m.aggregate(arr_ty, &vals);
            let tbl = s.m.constant_global("tbl", agg);
            let idx2 = s.m.i32(2);
            let cptr = s.m.element(b, tbl, idx2);
            let const_elem = s.m.load(b, cptr);

            // 2. Disjoint WriteDomain: LDS store + storeOutput do NOT invalidate SRV load,
            //    and LDS load forwards `tid` directly from preceding LDS store!
            let l1 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[srv, zero, u, m1, al4]);
            let x1 = s.m.extract(b, l1, 0);
            let lds = s.m.global("lds", arr_ty, 3);
            let lptr = s.m.element(b, lds, tid);
            s.m.store(b, lptr, tid);
            let lds_val = s.m.load(b, lptr);
            let l2 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[srv, zero, u, m1, al4]);
            let x2 = s.m.extract(b, l2, 0);
            let col0 = s.m.i8(0);
            s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &[zero, zero, col0, x1]);
            let l3 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[srv, zero, u, m1, al4]);
            let x3 = s.m.extract(b, l3, 0);

            // 3. Float negation algebra + unaryBits constant fold.
            let nz = s.m.f32(0x8000_0000);
            let neg_x2 = s.m.bin(b, Bin::Sub, nz, x2);
            let sub_x1_x2 = s.m.bin(b, Bin::Add, x1, neg_x2);
            let dneg_x3 = {
                let n3 = s.m.bin(b, Bin::Sub, nz, x3);
                s.m.bin(b, Bin::Sub, nz, n3)
            };
            let fsum = s.m.bin(b, Bin::Add, sub_x1_x2, dneg_x3);
            let fbits = s.m.cast(b, Cast::Bitcast, fsum, s.t.i32);
            let k_hi = s.m.i32(0x0080_0000);
            let fhi = s.op(b, "unaryBits.i32", Attr::ReadNone, s.t.i32, 33, &[k_hi]);

            s.op(
                b,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                s.t.void,
                140,
                &[uav, four, u, const_elem, lds_val, fbits, fhi, m4, al4],
            );
            s.m.terminate(b, Term::Ret);
            s.m.optimise(ALL);

            assert_eq!(count_calls(&s.m, "dx.op.rawBufferLoad.f32").len(), 1);
            assert!(count_calls(&s.m, "dx.op.unaryBits.i32").is_empty());
            for &id in &s.m.blocks[b].body {
                assert!(!matches!(s.m.insts[id as usize].op, Op::Load(..)));
            }
            let stores = count_calls(&s.m, "dx.op.rawBufferStore.i32");
            let Op::Call(_, s_args) = &s.m.insts[stores[0] as usize].op else { unreachable!() };
            assert_eq!(s.m.int_k(s_args[4]), Some((32, 0x1234_5678)));
            assert_eq!(s_args[5], tid);
            assert_eq!(s.m.int_k(s_args[7]), Some((32, 8)));
        });
    }

    #[test]
    fn pr3510_vectorize_raw_loads_and_loadvec_bank0_composition() {
        for loadvec_on in [false, true] {
            with_load_vectorize_align(loadvec_on, || {
                with_w10_pr3510(true, || {
                    let mut s = Shader::new(false);
                    s.threads = Some([64, 1, 1]);
                    let b = s.entry;
                    let zero = s.m.i32(0);
                    let four = s.m.i32(4);
                    let u = s.m.undef(s.t.i32);
                    let m1 = s.m.i8(1);
                    let al4 = s.m.i32(4);
                    let tid = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[zero]);

                    let uav = s.root_uav_handle(0);
                    let srv1 = s.root_srv_handle(1);
                    let srv2 = s.root_srv_handle(2);
                    let srv3 = s.root_srv_handle(3);

                    // 4 const-offset loads across an LDS store -> coalesces to 1 v4 load (mask=15)!
                    let lds_arr = s.m.array(4, s.t.i32);
                    let lds = s.m.global("lds", lds_arr, 3);
                    let mut vals = Vec::new();
                    for (idx, k) in [0u32, 4, 8, 12].into_iter().enumerate() {
                        let ko = s.m.i32(k);
                        let ld = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[srv1, ko, u, m1, al4]);
                        vals.push(s.m.extract(b, ld, 0));
                        if idx == 1 {
                            let lp = s.m.element(b, lds, zero);
                            s.m.store(b, lp, tid);
                        }
                    }

                    // 2 dynamic aligned loads `Or(Shl(tid, 4), 0/4)` -> coalesces to 1 v2 load (mask=3)!
                    let base_shl = s.m.bin(b, Bin::Shl, tid, four);
                    let o4 = s.m.bin(b, Bin::Or, base_shl, four);
                    let la0 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[srv2, base_shl, u, m1, al4]);
                    let la1 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[srv2, o4, u, m1, al4]);
                    vals.push(s.m.extract(b, la0, 0));
                    vals.push(s.m.extract(b, la1, 0));

                    // Separated by rawBufferStore -> must stay 2 scalar loads!
                    let c100 = s.m.i32(100);
                    let c104 = s.m.i32(104);
                    let ls0 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[srv3, c100, u, m1, al4]);
                    vals.push(s.m.extract(b, ls0, 0));
                    s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, four, u, tid, u, u, u, m1, al4]);
                    let ls1 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[srv3, c104, u, m1, al4]);
                    vals.push(s.m.extract(b, ls1, 0));

                    let sum = vals.into_iter().reduce(|acc, x| s.m.bin(b, Bin::Add, acc, x)).unwrap();
                    let bits = s.m.cast(b, Cast::Bitcast, sum, s.t.i32);
                    s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[uav, zero, u, bits, u, u, u, m1, al4]);
                    s.m.terminate(b, Term::Ret);
                    s.m.optimise(ALL);

                    let masks_for = |h: V| -> Vec<u64> {
                        count_calls(&s.m, "dx.op.rawBufferLoad.f32")
                            .into_iter()
                            .filter_map(|id| match &s.m.insts[id as usize].op {
                                Op::Call(_, args) if args[1] == h => s.m.int_k(args[4]).map(|(_, k)| k),
                                _ => None,
                            })
                            .collect()
                    };
                    assert_eq!(masks_for(srv1), vec![15], "loadvec_on={loadvec_on}");
                    assert_eq!(masks_for(srv2), vec![3], "loadvec_on={loadvec_on}");
                    assert_eq!(masks_for(srv3), vec![1, 1], "loadvec_on={loadvec_on}");
                });
            });
        }
    }

    #[test]
    fn pr3510_reciprocal_pairs_propagate_lane_b_arcp_and_respect_pr3251_ssr_rounded_guard() {
        // Build a Wave64 module with TWO `1.0 / x` reciprocals:
        // 1. `rcp_plain`: pure float reciprocal exported to `dx.op.storeOutput.f32`
        //    -> MUST receive `RECIPROCAL | RELAXED_FP` (`30`) on BOTH Lane A and Lane B when W10-PR3510 is ON!
        // 2. `rcp_ssr_3251`: `#3251` scoped SSR `rcp_rounded`-style reciprocal whose quotient is
        //    bitcast to `i32` and mantissa-masked (`And(_, 0x7f_ffff)`) before export
        //    -> MUST NEVER receive `arcp` (`flags == 0` on BOTH lanes, even if pre-marked)!
        let build_paired_rcp = |pr3510_on: bool| -> Vec<u8> {
            with_w10_pr3510(pr3510_on, || {
                let mut m = Module::default();
                let void = m.void();
                let i32t = m.int(32);
                let f32t = m.float();
                let main_ty = m.func_ty(void, vec![]);
                m.ptr(main_ty);
                m.function("main", main_ty, None, true);
                let lane_ty = m.func_ty(i32t, vec![i32t]);
                m.ptr(lane_ty);
                let lane_fn = m.function("dx.op.waveGetLaneIndex", lane_ty, Some(Attr::ReadOnly), false);
                let exp_ty = m.func_ty(void, vec![i32t, i32t, i32t, i32t, f32t]);
                m.ptr(exp_ty);
                let exp_fn = m.function("dx.op.storeOutput.f32", exp_ty, Some(Attr::NoUnwind), false);

                let b = m.new_block();
                let op111 = m.i32(111);
                let z = m.i32(0);
                let c1 = m.i32(1);
                let one_f = m.f32(1.0f32.to_bits());
                let two_f = m.f32(2.0f32.to_bits());
                let frac_mask = m.i32(0x007f_ffff);

                let lane = m.call(b, lane_fn, vec![op111]);
                let lane_p1 = m.bin(b, Bin::Add, lane, c1);
                let x = m.cast(b, Cast::UiToFp, lane_p1, f32t);

                // Plain reciprocal -> eligible for `arcp`.
                let rcp_plain = m.bin(b, Bin::SDiv, one_f, x);
                m.mark_fast_math(rcp_plain);

                // `#3251` `rcp_rounded` guarded reciprocal -> inspects mantissa bits, MUST keep flags = 0!
                let x2 = m.bin(b, Bin::Add, x, two_f);
                let rcp_ssr = m.bin(b, Bin::SDiv, one_f, x2);
                // Even if tentatively pre-marked, `mark_pr3510_reciprocals` + `relax_graphics_alu` must scrub/veto it!
                m.mark_fast_math(rcp_ssr);
                let rcp_bits = m.cast(b, Cast::Bitcast, rcp_ssr, i32t);
                let mant = m.bin(b, Bin::And, rcp_bits, frac_mask);
                let refined_bits = m.bin(b, Bin::Sub, rcp_bits, mant);
                let rcp_refined = m.cast(b, Cast::Bitcast, refined_bits, f32t);

                m.call(b, exp_fn, vec![z, z, z, z, rcp_plain]);
                m.call(b, exp_fn, vec![z, c1, z, z, rcp_refined]);
                m.terminate(b, Term::Ret);

                m.pair_lanes(None).expect("pair_lanes must succeed");
                m.optimise(ALL);
                let flags = m.relax_graphics_alu();
                m.blocks[b]
                    .body
                    .iter()
                    .filter_map(|&id| match m.insts[id as usize].op {
                        Op::Bin(Bin::SDiv, ..) => Some(flags.get(id as usize).copied().unwrap_or(0)),
                        _ => None,
                    })
                    .collect()
            })
        };

        // When W10-PR3510 is OFF: `pair_lanes` only keeps `fast_math_sites` on Lane A (`[30, 0, 0, 0]`).
        let flags_off = build_paired_rcp(false);
        assert_eq!(flags_off.len(), 4, "2 reciprocals x 2 paired lanes");
        assert_eq!(
            flags_off.iter().filter(|&&f| f == 30).count(),
            1,
            "OFF leaves Lane-B reciprocal unflagged"
        );
        assert_eq!(
            flags_off.iter().filter(|&&f| f == 0).count(),
            3,
            "OFF keeps #3251 SSR reciprocals strict"
        );

        // When W10-PR3510 is ON: BOTH Lane A and Lane B plain reciprocals get `30` (`arcp | nnan | ninf | nsz`),
        // while BOTH Lane A and Lane B `#3251` `rcp_rounded` reciprocals remain strictly `0`!
        let flags_on = build_paired_rcp(true);
        assert_eq!(flags_on.len(), 4);
        assert_eq!(
            flags_on,
            vec![30, 30, 0, 0],
            "ON must propagate arcp to both paired lanes of plain rcp while keeping #3251 SSR rounded rcp at 0"
        );
    }
}
