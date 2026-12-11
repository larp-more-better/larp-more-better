//! Rules for single programs, keyed by hash: what the general forms cannot give a program, and
//! what in its console code justifies the exception. The title is never updated, so a program's
//! code never changes and a rule here is for good. A rule belongs here when only that program
//! needs it; what many programs need is a rule of the translation itself.
//!
//! Three kinds of rule, each with the key available where it is consulted:
//!
//! - Replaced code ([`CODE`]): a stretch of the program's GFX10 code is swapped for other
//!   GFX10 code before the program is decoded (a program may have several such stretches),
//!   on a host of 32-lane waves or on every host as the rule says ([`replace_code`],
//!   consulted from [`crate::native::NativeProgram::patched_code`], which every translation
//!   path builds its IR from). What follows – IR, structurisation, lowering – then treats the
//!   program like any other. The key is the length and FNV-1a of the code, the only bytes
//!   that path holds.
//! - Lowering rules ([`Rules`], [`TABLE`]): what the lowering does differently for the
//!   program ([`rules`], entered in `emit` for every form tried). The key is the first 8
//!   bytes of the BLAKE3 hash of the container's `DXIL` part (the console code and its stage
//!   data): the 16 hex digits whose first 8 the `translate` tool prints as `~code` beside a
//!   container's `#hash`.
//!
//! - Rules by the program's own hash ([`Rule`], [`WHOLE`], [`IDLE_LDS_READS`], and the
//!   lowering lists [`ALIKE`], [`HALF_WAVE_LDS`], [`BATCHED_LANE_READS`], [`COUNTED_VIEWS`],
//!   [`CHOSEN_SAMPLERS`], [`OWN_BARRIERS`], [`ORDERED_VIEWS`], [`EXCHANGED_ADDS`],
//!   [`BOUNDED_SCALAR_READS`], [`STRIPPED_GONE`]): a
//!   form chosen for the program in `emit`, or a lowering detail ([`rule`], [`idle_lds_reads`],
//!   [`lowering`], [`stripped_gone`]: the lists' analyses are general, the lists say for which
//!   programs they are on). The key is the hash a program is known by ([`hash`]): the first 16 hex digits of the BLAKE3 of
//!   its container, which the saved shaders, the logs and the crash reports name it with.
//!
//! Containers that differ only around the code share either of the first two keys, so such a
//! rule holds for each of them; a rule of the third kind is for the one container.

use crate::dxbc::{Container, FourCC, u32_at};
use crate::gfx10::Encoding;
use crate::ir::Reg;
use crate::native::{HwStage, NativeProgram};

/// A stretch of one program's code replaced by other code.
pub(crate) struct Code {
    /// The key: the length in bytes and the FNV-1a (64-bit) of the program's GFX10 code as
    /// stored, which is what is replaced. (Containers that differ only around the code share a
    /// rule.)
    pub len: usize,
    pub fnv: u64,
    /// The bytes replaced, `from..to`: `words`, then `s_nop` up to `to`.
    pub from: usize,
    pub to: usize,
    pub words: &'static [u32],
    /// Whether the rule holds on every host, or only on one of 32-lane waves (code that has
    /// no form there; a host with the console's waves runs the title's code as it is).
    pub every_host: bool,
}

/// The table.
pub(crate) const CODE: &[Code] = include!("by_hash/code.rs");

/// The replacement of CS_DefragHeap_ComputeRelocations' scan (0xcc..0x5dc), for the two builds
/// of the program in [`CODE`]: see the comment of the first.
const DEFRAG_SCAN: &[u32] = include!("by_hash/defrag_scan.rs");

const S_NOP: u32 = 0xBF80_0000;

/// The rules of [`CODE`] for a program's GFX10 code as stored, on this host, in the table's
/// order: a program may have several, each a stretch of its own.
fn code_rules(code: &[u8]) -> impl Iterator<Item = &'static Code> {
    let (len, fnv) = (code.len(), code_key(code));
    CODE.iter()
        .filter(|r| r.every_host || super::host_uses_wave32())
        .filter(move |r| r.len == len && r.fnv == fnv)
}

/// `code` (a program's GFX10 code as stored) with what [`CODE`] replaces in that program on
/// this host.
pub(crate) fn replace_code(code: &mut [u8]) {
    let rules: Vec<&Code> = code_rules(code).collect();
    for rule in rules {
        let words = rule.words.iter().copied().chain(std::iter::repeat(S_NOP));
        for (at, word) in (rule.from..rule.to).step_by(4).zip(words) {
            code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
}

/// The FNV-1a (64-bit) of a program's code as stored: with the code's length, the key of a
/// [`Code`] rule.
pub fn code_key(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// What is overridden for one program. The default overrides nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Rules {
    /// `ds_swizzle_b32` gives 0 for a source lane outside EXEC, as the ISA has it (the
    /// instruction reads `thread_valid[j] ? data[j] : 0`), where every lane of the wave walks
    /// the code and EXEC is each lane's guard. Without the rule a swizzle reads whatever the
    /// source lane's register holds.
    pub swizzle_exec: bool,
    /// Registers whose values coming into a join over one of its edges the console never
    /// reads ([`Unread`]): the lowering takes those edges for dead (`Lower::live_edges`), so a
    /// value without a host form there stops nothing. The entry's comment says why no lane
    /// that comes that way reads them.
    pub unread: &'static [Unread],
}

/// Registers no lane carries to a read over one edge into a join: the join's and the
/// predecessor's block, each by the offset of its first instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unread {
    pub join: usize,
    pub from: usize,
    pub regs: &'static [Reg],
}

/// (code hash, the saved container and the program's name, what is overridden).
const TABLE: &[(u64, &str, Rules)] = include!("by_hash/rules.rs");

/// The key of the program in `c`: see the module notes. None without a `DXIL` part.
fn key(c: &Container) -> Option<u64> {
    let code = c.part(FourCC::DXIL)?.data;
    let hash = blake3::hash(code);
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash.as_bytes()[..8]);
    Some(u64::from_be_bytes(first))
}

/// The rules of the program in `c`.
pub(super) fn rules(c: &Container) -> Rules {
    let Some(key) = key(c) else {
        return Rules::default();
    };
    let Some(row) = TABLE.iter().find(|row| row.0 == key) else {
        return Rules::default();
    };
    row.2
}

thread_local! {
    /// The rules of the program being emitted on this thread ([`enter`]).
    static CURRENT: std::cell::Cell<Rules> =
        const { std::cell::Cell::new(Rules { swizzle_exec: false, unread: &[] }) };
}

/// Restores the rules that held before [`enter`] when dropped.
pub(super) struct Entered(Rules);

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.set(self.0);
    }
}

/// Makes `rules` the current ones on this thread until the result is dropped: the lowering
/// reads them ([`current`]) for every form of the program it tries.
pub(super) fn enter(rules: Rules) -> Entered {
    Entered(CURRENT.replace(rules))
}

/// The rules of the program being emitted on this thread; none outside [`enter`].
pub(super) fn current() -> Rules {
    CURRENT.get()
}

thread_local! {
    /// The hash of the program being emitted on this thread ([`enter_hash`]).
    static HASH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Restores the hash that held before [`enter_hash`] when dropped.
pub(super) struct EnteredHash(u64);

impl Drop for EnteredHash {
    fn drop(&mut self) {
        HASH.set(self.0);
    }
}

/// Makes `hash` ([`hash`]) the current program's on this thread until the result is dropped.
pub(super) fn enter_hash(hash: u64) -> EnteredHash {
    EnteredHash(HASH.replace(hash))
}

/// The hash of the program being emitted on this thread; 0 outside [`enter_hash`].
pub(super) fn current_hash() -> u64 {
    HASH.get()
}

/// What is done differently for a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form. For a program whose wave is its unit of work (a tile, a probe):
    /// each half-wave on its own would compute half-tile results.
    WaveWide,
    /// A console wave64 compute program on a host of 32-lane waves: before any other form
    /// for such a host, the program as the console runs it with every thread carrying two
    /// console lanes (`lane_pairs` in the parent module). A host wave then is a whole console
    /// wave and gives the wave-wide values itself: no group barrier, no group memory but the
    /// dword the host waves count themselves with. The entry's comment names the wave-wide
    /// values and why each half-wave's own would be wrong.
    LanePairs,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: before any approximate form, the program as the console runs it. The
    /// per-lane branches around its wave-wide values are taken by the whole console wave
    /// (`widen` in the parent module, on the program with every skip left in), and the two
    /// host waves exchange those values through group memory. The entry's comment names the
    /// wave-wide values and why each half-wave's own would be wrong.
    ///
    /// Unlike [`Rule::WaveWide`] it is tried after the exact forms, with the resources
    /// (waterfall proofs) tracked on the per-lane form of the program and with the lowering's
    /// rules for console branches (`lower::with_console_branches`: lane loops kept whole in
    /// their regions, values made of scalars read without an exchange).
    ConsoleBranches,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form – and its first-lane reads of values made of scalars alone
    /// given as what each thread's scalars make (`lower::with_made`, `made`), with no
    /// exchange. For a program whose wave is its unit of work: each half-wave on its own would
    /// compute half-wave results.
    ///
    /// Not `emit`'s own wave-wide form, which starts from the program with its skips left
    /// out: there a wave with no lane in EXEC walks into loops the console never enters with
    /// EXEC empty, and a loop left by a VCC test (`s_cbranch_vccz` back while no lane's compare
    /// holds) never ends, since no lane's compare can hold. It runs to the iteration limit
    /// with every group barrier inside it, which is what stood on the card in four runs
    /// (`ptfx_CS_lightAtlas_Sprite`, 0x3898..0x612c, entered with the skip at 0x377c gone).
    WaveWideMade,
    /// A console wave64 compute program on a host of 32-lane waves whose only wave-wide values
    /// are the allocation idiom's (`lower::wave_local` proves it, or the rule does nothing):
    /// before any other form, each host wave as a wave of its own (`lower::with_local_waves`).
    /// Each host wave counts its own lanes and reserves its own slots with its own atomic add:
    /// no group barrier and no group memory but the dword the host waves count themselves with.
    /// For a program whose first form translates, with the two host waves exchanging lane masks
    /// and the reservation's base through group memory, and loses one host wave's slots on a
    /// host: the entry's comment says what was seen.
    LocalWaves,
}

const WHOLE: &[(u64, Rule)] = include!("by_hash/whole.rs");

/// Programs whose LDS reads stay inside the group's memory in the lanes outside EXEC
/// (`lower::with_idle_lds_reads`). Each of them runs on a host of 32-lane waves in a form that
/// leaves skips or early-outs out, so that every lane walks to the group barriers its LDS
/// accesses need; the lanes the console keeps out of a region then stand at its `ds_read`s
/// with whatever their address registers last held (the places of each program with its
/// entries).
// The same holds for every program that reads LDS under a guard; the rule is by hash only so
// that the other programs' translations stay as they are.
const IDLE_LDS_READS: &[u64] = include!("by_hash/idle_lds_reads.rs");

/// Whether the program in `c` is one of [`IDLE_LDS_READS`].
pub(super) fn idle_lds_reads(c: &Container) -> bool {
    idle_lds_reads_of(hash(c))
}

fn idle_lds_reads_of(h: u64) -> bool {
    IDLE_LDS_READS.contains(&h)
}

const IDLE_RAW_LOADS: &[u64] = include!("by_hash/idle_raw_loads.rs");

pub(super) fn idle_raw_loads(c: &Container) -> bool {
    idle_raw_loads_of(hash(c))
}

fn idle_raw_loads_of(h: u64) -> bool {
    IDLE_RAW_LOADS.contains(&h)
}

/// Programs that are one console wave per group and keep wave-uniform data in VGPRs: the
/// lowering asks [`super::alike`] what every lane of the console wave holds alike and which
/// blocks the wave reaches together, instead of the plainer `lower::lane_uniform` and
/// `lower::all_lane_blocks`. A first-lane read of a value alike in every lane is then the
/// lane's own value (no exchange), and a branch on such values is one the wave takes
/// together (the two host waves can meet behind it).
const ALIKE: &[u64] = include!("by_hash/alike.rs");

/// Programs whose LDS is read and written in one lane-branch region that only lanes of one
/// half of the console wave enter (`lower::lds_meetings` with the lane's number): one host wave
/// holds all of them, and the halves meet before and after the region.
const HALF_WAVE_LDS: &[u64] = include!("by_hash/half_wave_lds.rs");

/// Programs whose lane reads (`v_readlane_b32` at a lane of the other host wave, in a block
/// every lane runs) that stand together in one block share their two group barriers, one LDS
/// dword each (`Lower::lane_reads`).
const BATCHED_LANE_READS: &[u64] = include!("by_hash/batched_lane_reads.rs");

/// Programs that load a 4-dword buffer view from their table only to read its record count
/// (dword 2) as a number, and use the view for nothing else (`Lower::descriptor_data`): the
/// count is the host view's size over the stride of the program's used-resource entry, as for
/// a view an instruction uses.
const COUNTED_VIEWS: &[u64] = include!("by_hash/counted_views.rs");

/// Programs whose immediate sampler is one of two constants by the branch the wave took
/// (`Lower::chosen_samplers`): each constant gets a static sampler of its own, the sample is made
/// with each at the same place and coordinates, and each channel is taken from the sample of the
/// edge the wave came into the join by. The host has no sampler handle that control flow picks
/// (neither a phi nor a select of handles), so the program does not translate otherwise. What
/// the console code does, and the places of each program: with the entries.
const CHOSEN_SAMPLERS: &[u64] = include!("by_hash/chosen_samplers.rs");

/// Programs of several console waves per group, on a host of 32-lane waves, whose LDS needs no
/// barrier beyond the console's own when each host wave runs as a wave of its own (local waves,
/// `lower::with_local_waves`): between two of the console's `s_barrier`s, every LDS dword that
/// one lane writes and another lane reads is touched only by atomics, or by one lane alone. The
/// two host waves of a console wave then keep every order the program relies on without the
/// group barriers a console wave split in two otherwise gets before its LDS accesses
/// (`lower::lds_meetings`), and the wave-wide values are the allocation idiom's, whose
/// reservation may be an atomic add on a counter in LDS (`lower::wave_local`), shared by the
/// whole group as a buffer counter is by every group. These programs' local waves reserve no
/// exchange dwords. (The host waves' own count, `wave_base`, keeps its barrier in the prologue.)
///
/// The number is the LDS the program's own arrays take, in dwords (the console allocates in
/// 512-byte steps): the dword the host waves count themselves with (`wave_base`) goes after it,
/// inside the 32 KiB a host group may have. Every form of the program gets its LDS cut to that
/// number, so the program must not reach past it: say in the entry what bounds its addresses.
const OWN_BARRIERS: &[(u64, u32)] = include!("by_hash/own_barriers.rs");

/// Pixel programs whose unordered views are all rasterizer ordered on the console (its
/// primitive-ordered section, which waits for the earlier overlapping waves before it reads
/// and writes them): every UAV handle of the program is declared rasterizer ordered
/// (`Shader::heap_handle`). What in the console code shows which views the section orders:
/// with the entries.
const ORDERED_VIEWS: &[u64] = include!("by_hash/ordered_views.rs");

/// Compute programs whose LDS atomic adds (`ds_add_u32`, `ds_add_rtn_u32`) are emitted as a
/// compare-exchange loop on the dword (`lower::Lower::lds_exchanged_add`) instead of an
/// `atomicrmw add`: the same value stored, the same old value returned, for a host driver that
/// refuses the pipeline of the program with the atomic add. What the program adds and what
/// the driver refuses: with the entries.
const EXCHANGED_ADDS: &[u64] = include!("by_hash/exchanged_adds.rs");

/// Programs whose scalar buffer reads (`s_buffer_load_dword*`) of a table's SRV at an offset
/// the code computes must stop at the title's view (`Lower::smem`): each such entry is taken
/// as a slot alone (`HostShader::slot_views`), so the host binds a raw view with the title's
/// bounds and D3D12 gives zero past it, as the console's range check does. Elsewhere the
/// entry may be served from the whole-heap view (`BYTES_IN_HEAP`), which keeps the view's
/// start but not its end. What the program reads past its view: with the entries.
const BOUNDED_SCALAR_READS: &[u64] = include!("by_hash/bounded_scalar_reads.rs");

/// The lowering details switched on for one program. The default switches nothing on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Lowering {
    /// [`ALIKE`].
    pub alike: bool,
    /// [`HALF_WAVE_LDS`].
    pub halves: bool,
    /// [`BATCHED_LANE_READS`].
    pub batch: bool,
    /// [`COUNTED_VIEWS`].
    pub counted: bool,
    /// [`CHOSEN_SAMPLERS`].
    pub chosen_samplers: bool,
    /// [`OWN_BARRIERS`]: the dwords of LDS the program's own arrays take.
    pub own_barriers: Option<u32>,
    /// [`ORDERED_VIEWS`].
    pub ordered_views: bool,
    /// [`EXCHANGED_ADDS`].
    pub exchanged_adds: bool,
    /// [`BOUNDED_SCALAR_READS`].
    pub bounded_scalar_reads: bool,
    /// Table view containing a scalar unsigned UAV: user-data index and table dword.
    pub uint_buffer: Option<(u8, u32)>,
    pub linear_shadow_atlas_b: Option<(u8, u32)>,
}

/// The lowering details of the program in `c`.
pub(super) fn lowering(c: &Container) -> Lowering {
    lowering_of(hash(c))
}

fn lowering_of(h: u64) -> Lowering {
    Lowering {
        alike: ALIKE.contains(&h),
        halves: HALF_WAVE_LDS.contains(&h),
        batch: BATCHED_LANE_READS.contains(&h),
        counted: COUNTED_VIEWS.contains(&h),
        chosen_samplers: CHOSEN_SAMPLERS.contains(&h),
        own_barriers: OWN_BARRIERS.iter().find(|e| e.0 == h).map(|e| e.1),
        ordered_views: ORDERED_VIEWS.contains(&h),
        exchanged_adds: EXCHANGED_ADDS.contains(&h),
        bounded_scalar_reads: BOUNDED_SCALAR_READS.contains(&h),
        // The shadow and raster classifiers access packed tile flags through R32_UINT.
        uint_buffer: matches!(h, 0x9991e29feaa26e3e | 0x67353810417f6c19 | 0x4e9b58cc637d9272)
            .then_some((4, 480)),
        // CS_TraceShadowRays_ScreenSpaceOnly{FullRes,Checkerboard} write Atlas A
        // (+0x140, dword 80) and final Atlas B (+0x160, dword 88) directly while
        // bypassing the PoissonDisc denoisers. Repack Atlas B to linear visibility
        // so TL_PS_* (which reads byte / 255) and next-frame history reads match
        // the 7 HLSL replacements (#2806, #3096).
        linear_shadow_atlas_b: (super::w10_pr3854_enabled() && w10_pr3854_applies(h)).then_some((5, 88)),
    }
}

thread_local! {
    /// The lowering details of the program being emitted on this thread ([`enter_lowering`]).
    static LOWERING: std::cell::Cell<Lowering> =
        const { std::cell::Cell::new(Lowering {
            alike: false,
            halves: false,
            batch: false,
            counted: false,
            chosen_samplers: false,
            own_barriers: None,
            ordered_views: false,
            exchanged_adds: false,
            bounded_scalar_reads: false,
            uint_buffer: None,
            linear_shadow_atlas_b: None,
        }) };
}

/// Restores the details that held before [`enter_lowering`] when dropped.
pub(super) struct EnteredLowering(Lowering);

impl Drop for EnteredLowering {
    fn drop(&mut self) {
        LOWERING.set(self.0);
    }
}

/// Makes `l` the current details on this thread until the result is dropped: the lowering
/// reads them ([`current_lowering`]) for every form of the program it tries.
pub(super) fn enter_lowering(l: Lowering) -> EnteredLowering {
    EnteredLowering(LOWERING.replace(l))
}

/// The lowering details of the program being emitted on this thread; none outside
/// [`enter_lowering`].
pub(super) fn current_lowering() -> Lowering {
    LOWERING.get()
}

/// Programs whose stripped forms (`ir::without_early_outs`, `ir::without_skips`, alone or under
/// the wave-wide branches) keep each `s_cbranch_execz` they leave out as a mark, and keep a wave
/// that has no lane left there from what the console does not run behind it (`ir::gone_on`,
/// `lower::Lower::gone`): at an early-out it ends; behind a skip it loads and stores nothing and
/// leaves every loop at its next test. What in the console code asks for it: with the entries.
///
/// Keyed by hash so that no other program reaches the code: CS_ClusterLightsWorldSpace
/// (d3e5b737ea7cc150), whose APPROXIMATE local-waves form also leaves early-outs out, chose
/// another form with it and stays as it was.
pub(super) const STRIPPED_GONE: &[u64] = include!("by_hash/stripped_gone.rs");

/// Whether the program in `c` is one of [`STRIPPED_GONE`].
pub(super) fn stripped_gone(c: &Container) -> bool {
    stripped_gone_of(hash(c))
}

fn stripped_gone_of(h: u64) -> bool {
    STRIPPED_GONE.contains(&h)
}

pub(super) fn e3_excluded(h: u64) -> bool {
    stripped_gone_of(h)
        || h == super::CLUSTER_LIGHTS_WORLD_SPACE_HASH
        || matches!(rule_of(h), Some(Rule::LocalWaves | Rule::WaveWideMade))
}

/// The hash `c` is known by, as a number (its 16 hex digits).
pub(super) fn hash(c: &Container) -> u64 {
    let h = blake3::hash(c.raw);
    u64::from_be_bytes(h.as_bytes()[..8].try_into().expect("8 bytes"))
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_RULE: std::cell::Cell<Option<Rule>> = const { std::cell::Cell::new(None) };
}

/// The rule for the program in `c`, if it has one.
pub(super) fn rule(c: &Container) -> Option<Rule> {
    rule_of(hash(c))
}

fn rule_of(h: u64) -> Option<Rule> {
    #[cfg(test)]
    if let Some(rule) = TEST_RULE.get() {
        return Some(rule);
    }
    WHOLE.iter().find(|e| e.0 == h).map(|e| e.1)
}

/// [`rules_for`] of a program no table names.
pub const NO_RULES: [u8; 32] = [0; 32];

/// The rules by hash that apply to the program in `container`, as one digest of their values
/// (not of their source text, so that a comment or the order of a table's entries changes
/// nothing): what each lookup above gives for it, the same lookups [`super::translate`]
/// consults, and the [`super::sites`] entry ([`super::sites::feed`]), each in a canonical
/// encoding behind a tag of its own; [`NO_RULES`] when none applies. The shader cache keys
/// each translation on it (`larp-gpu` `shader_cache`), and the tables' data files
/// (`by_hash/`, `sites/`) are not among the translator's sources ([`crate::sources`]): an
/// entry edited, added or removed changes the key of the programs it applies to and of no
/// other. What an entry's fields mean is this file's and the lowering's code, which are.
pub fn rules_for(container: &[u8]) -> [u8; 32] {
    let Ok(c) = Container::parse(container) else {
        return NO_RULES;
    };
    let program = super::translated_program(&c).ok();
    rules_for_program(&c, program.as_ref())
}

pub(super) fn rules_for_program(c: &Container, program: Option<&crate::native::NativeProgram>) -> [u8; 32] {
    let h = hash(c);
    let mut f = Feed(blake3::Hasher::new());
    let mut any = false;
    // [`CODE`], by the code of the program `translate` builds from
    // (`NativeProgram::patched_code`), on this host
    for rule in program.into_iter().flat_map(|p| code_rules(&p.code)) {
        let Code { len, fnv, from, to, words, every_host } = rule;
        f.u64(1);
        f.usize(*len);
        f.u64(*fnv);
        f.usize(*from);
        f.usize(*to);
        f.list(words, |f, &w| f.u32(w));
        f.bool(*every_host);
        any = true;
    }
    // [`TABLE`], by the code's key
    let r = rules(c);
    if r != Rules::default() {
        let Rules { swizzle_exec, unread } = r;
        f.u64(2);
        f.bool(swizzle_exec);
        f.list(unread, |f, u| {
            let Unread { join, from, regs } = u;
            f.usize(*join);
            f.usize(*from);
            f.list(regs, |f, &r| f.reg(r));
        });
        any = true;
    }
    // [`WHOLE`]
    if let Some(rule) = rule_of(h) {
        f.u64(3);
        f.u64(match rule {
            Rule::WaveWide => 0,
            Rule::LanePairs => 1,
            Rule::ConsoleBranches => 2,
            Rule::WaveWideMade => 3,
            Rule::LocalWaves => 4,
        });
        any = true;
    }
    // the lowering lists
    let l = lowering_of(h);
    if l != Lowering::default() {
        feed_lowering(l, &mut f);
        any = true;
    }
    if idle_lds_reads_of(h) {
        f.u64(5);
        any = true;
    }
    if idle_raw_loads_of(h) {
        f.u64(11);
        any = true;
    }
    if stripped_gone_of(h) {
        f.u64(6);
        any = true;
    }
    // (tag 7)
    any |= super::sites::feed(h, &mut f);
    // (tag 8) Per-container `LARP_OPT_ACTIVE` translator toggles: only hash a
    // toggle into containers whose stage, signature, or ISA can actually consult it.
    if let Some(p) = program.as_ref() {
        any |= feed_translator_toggles(&c, p, &mut f);
    }
    if any { *f.0.finalize().as_bytes() } else { NO_RULES }
}

fn feed_lowering(l: Lowering, f: &mut Feed) {
    let Lowering {
        alike,
        halves,
        batch,
        counted,
        chosen_samplers,
        own_barriers,
        ordered_views,
        exchanged_adds,
        bounded_scalar_reads,
        uint_buffer,
        linear_shadow_atlas_b,
    } = l;
    f.u64(4);
    for on in [alike, halves, batch, counted, chosen_samplers] {
        f.bool(on);
    }
    match own_barriers {
        None => f.u64(0),
        Some(dwords) => {
            f.u64(1);
            f.u32(dwords);
        }
    }
    f.bool(ordered_views);
    f.bool(exchanged_adds);
    if let Some((user_data, dword)) = uint_buffer {
        f.u64(8);
        f.u64(u64::from(user_data));
        f.u32(dword);
    }
    // Only when on, so that the digest of every program the list does not name stays
    // as it was.
    if bounded_scalar_reads {
        f.u64(9);
    }
    if let Some((user_data, dword)) = linear_shadow_atlas_b {
        f.u64(10);
        f.u64(u64::from(user_data));
        f.u32(dword);
    }
}

fn sig_part_has_fp16(part: &[u8]) -> bool {
    let Ok(count) = u32_at(part, 0) else { return true };
    let Ok(base) = u32_at(part, 4) else { return true };
    for i in 0..count as usize {
        let Some(at) = (base as usize).checked_add(32 * i) else { return true };
        let (Ok(kind), Ok(raw)) = (u32_at(part, at + 12), u32_at(part, at + 16)) else {
            return true;
        };
        if kind == 0 && matches!(raw, 4..=6) {
            return true;
        }
    }
    false
}

fn container_has_fp16_sig(c: &Container, stage: HwStage) -> bool {
    let parts: &[FourCC] = match stage {
        HwStage::Ps => &[FourCC::ISG1],
        HwStage::Ms => &[FourCC::OSG1, FourCC::PSG1],
        _ => &[FourCC::OSG1],
    };
    parts.iter().any(|&fourcc| c.part(fourcc).is_some_and(|part| sig_part_has_fp16(part.data)))
}

fn code_uses_f16_ops(code: &[u8]) -> bool {
    let Ok(insts) = crate::gfx10::decode(code) else {
        return true;
    };
    insts.iter().any(|inst| {
        if inst.encoding == Encoding::Mimg
            && inst.words.get(1).is_some_and(|w1| (w1 >> 31) & 1 != 0)
        {
            return true;
        }
        inst.name().is_some_and(|name| {
            matches!(
                name,
                "v_fma_mix_f32"
                    | "v_fma_mixlo_f16"
                    | "v_fma_mixhi_f16"
                    | "v_cvt_pkrtz_f16_f32"
                    | "v_cvt_f16_f32"
                    | "v_cvt_f32_f16"
            ) || name.ends_with("_f16")
                || name.ends_with("_u16")
                || name.ends_with("_i16")
                || name.ends_with("_b16")
                || name.contains("_d16")
        })
    })
}

fn w6_mesh_f16_applies(c: &Container, p: &NativeProgram) -> bool {
    p.stage == HwStage::Ms
        || container_has_fp16_sig(c, p.stage)
        || code_uses_f16_ops(&p.patched_code())
}

fn w4_mesh_fp16_io_applies(c: &Container, p: &NativeProgram) -> bool {
    p.stage != HwStage::Cs && container_has_fp16_sig(c, p.stage)
}

fn w5_rayquery_dead_lds_applies(p: &NativeProgram) -> bool {
    p.stage == HwStage::Cs && matches!(p.io, crate::native::StageIo::Cs(cs) if cs.lds_bytes() > 0)
}

fn w5_t253_bypass_applies(p: &NativeProgram) -> bool {
    p.layout.iter().any(|r| r.root == crate::RootType::Table)
}

fn w5_wave_id_fast_applies(p: &NativeProgram) -> bool {
    p.stage == HwStage::Cs
        && p.wave64
        && super::host_uses_wave32()
        && matches!(p.io, crate::native::StageIo::Cs(cs) if {
            let g = cs.threads.iter().product::<u32>();
            g > 0 && g.is_multiple_of(32)
        })
}

fn code_has_backward_branch(code: &[u8]) -> bool {
    let Ok(insts) = crate::gfx10::decode(code) else {
        return true;
    };
    insts.iter().any(|inst| {
        if inst.encoding == Encoding::Sopp
            && inst
                .name()
                .is_some_and(|n| n == "s_branch" || n.starts_with("s_cbranch_"))
            && (inst.words[0] as u16 as i16) < 0
        {
            return true;
        }
        inst.encoding == Encoding::Sop1
            && inst
                .name()
                .is_some_and(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64"))
    })
}

fn w5_e2_lds_preload_applies(p: &NativeProgram) -> bool {
    p.stage == HwStage::Cs
        && matches!(p.io, crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() > 32)
        && code_has_backward_branch(&p.patched_code())
}

fn w7_cs_barrier_tgsm_applies(p: &NativeProgram) -> bool {
    if p.stage != HwStage::Cs {
        return false;
    }
    let Ok(insts) = crate::gfx10::decode(&p.patched_code()) else {
        return true;
    };
    let mut has_barrier = false;
    let mut has_uav_write = false;
    for inst in insts {
        if inst.encoding == Encoding::Sopp && inst.name() == Some("s_barrier") {
            has_barrier = true;
        } else if matches!(inst.encoding, Encoding::Mimg | Encoding::Mubuf | Encoding::Mtbuf)
            && inst.name().is_some_and(|n| n.contains("store") || n.contains("atomic"))
        {
            has_uav_write = true;
        }
        if has_barrier && has_uav_write {
            return true;
        }
    }
    false
}

fn feed_translator_toggles(c: &Container, p: &NativeProgram, f: &mut Feed) -> bool {
    let mut any = false;
    if super::mesh_f16_intrinsic_sram_enabled() && w6_mesh_f16_applies(c, p) {
        f.u64(8);
        f.u64(6);
        any = true;
    }
    if super::rayquery_dead_lds_enabled() && w5_rayquery_dead_lds_applies(p) {
        f.u64(8);
        f.u64(1);
        any = true;
    }
    if super::t253_bypass_enabled() && w5_t253_bypass_applies(p) {
        f.u64(8);
        f.u64(2);
        any = true;
    }
    if super::w5_wave_id_fast_enabled() && w5_wave_id_fast_applies(p) {
        f.u64(8);
        f.u64(3);
        any = true;
    }
    if super::w5_e2_lds_preload_enabled() && w5_e2_lds_preload_applies(p) {
        f.u64(8);
        f.u64(4);
        f.u64(1);
        any = true;
    }
    if super::w5_e3_stripped_gone_enabled()
        && super::e3_gate(p.stage, p.wave64, super::host_uses_wave32(), hash(c))
    {
        f.u64(8);
        f.u64(5);
        any = true;
    }
    if super::mesh_alloc_v2_enabled() && p.stage == HwStage::Ms {
        f.u64(8);
        f.u64(8);
        any = true;
    }
    if super::mesh_fp16_io_enabled() && w4_mesh_fp16_io_applies(c, p) {
        f.u64(8);
        f.u64(7);
        any = true;
    }
    if super::fast_math_enabled() && matches!(p.stage, HwStage::Ms | HwStage::Vs | HwStage::Ps) {
        f.u64(8);
        f.u64(9);
        any = true;
    }
    if super::cs_barrier_tgsm_enabled() && w7_cs_barrier_tgsm_applies(p) {
        f.u64(8);
        f.u64(10);
        any = true;
    }
    if super::load_vectorize_align_enabled() {
        f.u64(8);
        f.u64(11);
        any = true;
    }
    if super::packed_shifts_enabled() {
        f.u64(8);
        f.u64(12);
        any = true;
    }
    if super::wave_uniform_enabled() {
        f.u64(8);
        f.u64(13);
        any = true;
    }
    if super::dom_loads_waterfall_enabled() {
        f.u64(8);
        f.u64(14);
        any = true;
    }
    if super::finite_mul_enabled() {
        f.u64(8);
        f.u64(15);
        any = true;
    }
    if super::w10_pr3260_enabled() && w10_pr3260_applies(p) {
        f.u64(8);
        f.u64(16);
        any = true;
    }
    if super::w10_pr3854_enabled() && w10_pr3854_applies(hash(c)) {
        f.u64(8);
        f.u64(17);
        any = true;
    }
    if super::w10_mesh_dyn_counts_enabled() && p.stage == HwStage::Ms {
        f.u64(8);
        f.u64(18);
        any = true;
    }
    if super::w10_pr3908_enabled() && w10_pr3908_applies(p) {
        f.u64(8);
        f.u64(19);
        any = true;
    }
    if super::w10_pr3510_enabled() {
        f.u64(8);
        f.u64(20);
        any = true;
    }
    if super::w10_pr3883_enabled() {
        f.u64(8);
        f.u64(21);
        any = true;
    }
    if super::w10_pr3887_enabled() {
        f.u64(8);
        f.u64(22);
        any = true;
    }
    if super::w10_pr3825_enabled() {
        f.u64(8);
        f.u64(23);
        any = true;
    }
    any
}

fn w10_pr3260_applies(p: &NativeProgram) -> bool {
    let crate::native::StageIo::Ps { cb_shader_mask, .. } = p.io else {
        return false;
    };
    let rows = (0..8)
        .filter(|row| (cb_shader_mask >> (4 * row)) & 0xf != 0)
        .fold(0u32, |rows, row| rows | 1 << row);
    rows & (rows + 1) != 0
}

fn w10_pr3854_applies(h: u64) -> bool {
    matches!(h, 0xeb9a_057a_81d1_8c42 | 0xe6ac_855a_4cdd_b16d)
}

fn w10_pr3908_applies(p: &NativeProgram) -> bool {
    p.stage == HwStage::Cs && p.wave64 && super::host_uses_wave32()
}

/// The encoding [`rules_for`] digests: every number as 8 bytes little-endian, a list with its
/// length first, a choice by a number of its own.
pub(super) struct Feed(blake3::Hasher);

impl Feed {
    pub(super) fn u64(&mut self, v: u64) {
        self.0.update(&v.to_le_bytes());
    }

    pub(super) fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }

    pub(super) fn u32(&mut self, v: u32) {
        self.u64(u64::from(v));
    }

    pub(super) fn u8(&mut self, v: u8) {
        self.u64(u64::from(v));
    }

    pub(super) fn bool(&mut self, v: bool) {
        self.u64(u64::from(v));
    }

    pub(super) fn reg(&mut self, r: Reg) {
        match r {
            Reg::S(n) => {
                self.u64(0);
                self.u8(n);
            }
            Reg::Scc => self.u64(1),
            Reg::V(n) => {
                self.u64(2);
                self.u8(n);
            }
        }
    }

    pub(super) fn list<T>(&mut self, items: &[T], mut each: impl FnMut(&mut Self, &T)) {
        self.usize(items.len());
        for item in items {
            each(self, item);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each program once per table: of a hash [`TABLE`], [`WHOLE`] or [`OWN_BARRIERS`] names
    /// twice only the first entry would be read, and a list that names one twice holds a copy
    /// meant for another program. ([`CODE`] may hold several stretches of one program's code.)
    /// The tables are grouped by program family, not sorted; lookups and [`rules_for`] do not
    /// depend on the order.
    #[test]
    fn cull_water_patches_calming_info_uses_idle_lds_guard() {
        assert!(idle_lds_reads_of(0xcbf9b65f2249ba96));
    }

    #[test]
    fn plane_shot_uses_idle_lds_guard() {
        assert!(idle_lds_reads_of(0xbad01f53f53248e5));
    }

    #[test]
    fn plane_shot_raw_load_guard_names_only_its_buffer_program() {
        assert_eq!(IDLE_RAW_LOADS, &[0xe07a678d3f79d4cd]);
        assert!(!idle_raw_loads_of(0xbad01f53f53248e5));
        assert!(!idle_lds_reads_of(0xe07a678d3f79d4cd));
    }

    #[test]
    fn tables_name_each_program_once() {
        let tables: [(&str, Vec<u64>); 14] = [
            ("TABLE", TABLE.iter().map(|e| e.0).collect()),
            ("WHOLE", WHOLE.iter().map(|e| e.0).collect()),
            ("OWN_BARRIERS", OWN_BARRIERS.iter().map(|e| e.0).collect()),
            ("IDLE_LDS_READS", IDLE_LDS_READS.to_vec()),
            ("IDLE_RAW_LOADS", IDLE_RAW_LOADS.to_vec()),
            ("ALIKE", ALIKE.to_vec()),
            ("HALF_WAVE_LDS", HALF_WAVE_LDS.to_vec()),
            ("BATCHED_LANE_READS", BATCHED_LANE_READS.to_vec()),
            ("COUNTED_VIEWS", COUNTED_VIEWS.to_vec()),
            ("CHOSEN_SAMPLERS", CHOSEN_SAMPLERS.to_vec()),
            ("ORDERED_VIEWS", ORDERED_VIEWS.to_vec()),
            ("EXCHANGED_ADDS", EXCHANGED_ADDS.to_vec()),
            ("BOUNDED_SCALAR_READS", BOUNDED_SCALAR_READS.to_vec()),
            ("STRIPPED_GONE", STRIPPED_GONE.to_vec()),
        ];
        for (name, table) in tables {
            let mut seen = std::collections::HashSet::new();
            let twice: Vec<String> = table
                .iter()
                .filter(|&&h| !seen.insert(h))
                .map(|h| format!("{h:016x}"))
                .collect();
            assert!(twice.is_empty(), "{name} names {twice:?} more than once");
        }
    }

    /// The decoration blur's two programs, and no other, read their table's SRV with bounds.
    #[test]
    fn bounded_scalar_reads_name_the_decoration_blur_only() {
        for h in [0xfd67_a8f1_ed9d_bd52, 0x99c7_7b68_6a2d_332c] {
            let on = Lowering { bounded_scalar_reads: true, ..Lowering::default() };
            assert_eq!(lowering_of(h), on, "{h:016x}");
        }
        assert!(!lowering_of(0xfd67_a8f1_ed9d_bd53).bounded_scalar_reads);
        assert_eq!(BOUNDED_SCALAR_READS.len(), 2);
    }
}

#[cfg(test)]
mod tiled_shadow_tests {
    use super::stripped_gone_of;

    #[test]
    fn tiled_shadows_keep_distinct_routes_and_guarded_fallbacks() {
        let paired = [
            0xab5455fc6abb804f, 0x31d703207b51549a, 0x1d44a723bdebbf27,
            0x65de113e23fa4fdd, 0x466ec41d3f9d24c0, 0x56f3bf2d9388e5a7,
            0x240cb516c1af0bc3, 0xb4b0427232707598, 0xabd7a22106898c66,
            0xd7db57731ada919b, 0x804b342cb4b9d1e9, // existing MiscCB route
        ];
        for h in paired {
            assert_eq!(super::rule_of(h), Some(super::Rule::LanePairs), "{h:016x}");
            assert!(stripped_gone_of(h), "missing guarded fallback: {h:016x}");
        }
        // The six #432 routes, plus the translated fallback for plain Cascades.
        for h in [0xf133e35efed2a48a, 0x20b78ee12ecdb57d, 0xce79e9eba7ae0348,
                  0xfa0bd10a35bfef3c, 0x922e1d0ee1e19a85, 0xbe6ce5d849d51127,
                  0x191ecaed66eea3b1] {
            assert_eq!(super::rule_of(h), None, "{h:016x}");
            assert!(stripped_gone_of(h), "missing guarded form: {h:016x}");
        }
    }
}


#[cfg(test)]
mod w6_cache_scoping_tests {
    use super::*;

    pub(super) fn synthetic_container(stage: HwStage, code: &[u32], sig_part: Option<(FourCC, u32)>) -> Vec<u8> {
        synthetic_container_with_kind(stage, code, sig_part.map(|(f, r)| (f, 0, r)))
    }

    fn synthetic_container_with_kind(
        stage: HwStage,
        code: &[u32],
        sig_part: Option<(FourCC, u32, u32)>,
    ) -> Vec<u8> {
        fn w32(b: &mut [u8], at: usize, v: u32) {
            b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        fn w64(b: &mut [u8], at: usize, v: u64) {
            b[at..at + 8].copy_from_slice(&v.to_le_bytes());
        }

        const RECORD: usize = 0x68;
        const STAGE_DATA: usize = RECORD + 0x54;
        let stage_len = match stage {
            HwStage::Cs => 0x34,
            HwStage::Vs => 0x18c,
            HwStage::Ms => 0x450,
            HwStage::Ps => 0x14c + 8 * (4 + 10 * 40),
            _ => unreachable!(),
        };
        let code_at = STAGE_DATA + stage_len;
        let mut payload = vec![0u8; code_at];
        w64(&mut payload, 0, 6);
        for slot in [0x08, 0x10, 0x18, 0x20, 0x28, 0x30, 0x48, 0x60] {
            w64(&mut payload, slot, 0xDEAD_BEEF_DEAD_BEEF);
        }
        let slot_at = match stage {
            HwStage::Vs => 0x28,
            HwStage::Ps => 0x30,
            HwStage::Ms => 0x48,
            HwStage::Cs => 0x60,
            _ => unreachable!(),
        };
        w64(&mut payload, slot_at, RECORD as u64);
        w64(&mut payload, RECORD, code_at as u64);
        w64(&mut payload, RECORD + 8, (code.len() * 4) as u64);
        w32(&mut payload, RECORD + 0x14, 1 << 5);
        match stage {
            HwStage::Cs => {
                w32(&mut payload, STAGE_DATA + 0x28, 64);
                w32(&mut payload, STAGE_DATA + 0x2c, 1);
                w32(&mut payload, STAGE_DATA + 0x30, 1);
            }
            HwStage::Ps => {
                for mrt in 0..8 {
                    w32(&mut payload, STAGE_DATA + 0x14c + mrt * (4 + 10 * 40), u32::MAX);
                }
            }
            HwStage::Vs | HwStage::Ms => {}
            _ => unreachable!(),
        }
        payload.extend(code.iter().flat_map(|w| w.to_le_bytes()));

        let mut fssm = b"FSSM".to_vec();
        fssm.extend(0x101_u32.to_le_bytes());
        fssm.extend((payload.len() as u64).to_le_bytes());
        fssm.extend(payload);
        let mut compressed = vec![0u8; zlib_rs::compress_bound(fssm.len())];
        let (packed, status) = zlib_rs::compress_slice(&mut compressed, &fssm, Default::default());
        assert_eq!(status, zlib_rs::ReturnCode::Ok);

        let mut dxil_part = vec![0u8; 24 + 24];
        w32(&mut dxil_part, 0, 0x50066);
        dxil_part[8..12].copy_from_slice(b"DXIL");
        w32(&mut dxil_part, 12, 0x106);
        dxil_part[24..28].copy_from_slice(b"XDAT");
        w32(&mut dxil_part, 28, 1);
        w32(&mut dxil_part, 32, 0x24);
        w32(&mut dxil_part, 36, 0x0d);
        w32(&mut dxil_part, 40, 48);
        w32(&mut dxil_part, 44, (24 + packed.len()) as u32);
        dxil_part.extend_from_slice(b"XBCH");
        dxil_part.extend_from_slice(&3_u32.to_le_bytes());
        dxil_part.extend_from_slice(&(packed.len() as u64).to_le_bytes());
        dxil_part.extend_from_slice(&(fssm.len() as u64).to_le_bytes());
        dxil_part.extend_from_slice(packed);

        let mut parts: Vec<(FourCC, Vec<u8>)> = vec![(FourCC::DXIL, dxil_part)];
        if let Some((fourcc, sys_val, raw_comp)) = sig_part {
            let mut sig = Vec::new();
            sig.extend_from_slice(&1_u32.to_le_bytes());
            sig.extend_from_slice(&8_u32.to_le_bytes());
            sig.extend_from_slice(&0_u32.to_le_bytes());
            sig.extend_from_slice(&(8 + 32_u32).to_le_bytes());
            sig.extend_from_slice(&0_u32.to_le_bytes());
            sig.extend_from_slice(&sys_val.to_le_bytes());
            sig.extend_from_slice(&raw_comp.to_le_bytes());
            sig.extend_from_slice(&0_u32.to_le_bytes());
            sig.extend_from_slice(&[0x0f, 0x0f, 0, 0]);
            sig.extend_from_slice(&0_u32.to_le_bytes());
            sig.extend_from_slice(b"TEXCOORD\0");
            parts.push((fourcc, sig));
        }

        let header_len = 0x20 + 4 * parts.len();
        let mut out = vec![0u8; header_len];
        out[..4].copy_from_slice(b"DXBC");
        w32(&mut out, 0x14, 1);
        w32(&mut out, 0x1c, parts.len() as u32);
        for (i, (fourcc, data)) in parts.into_iter().enumerate() {
            let off = out.len();
            w32(&mut out, 0x20 + 4 * i, off as u32);
            out.extend_from_slice(&fourcc.0);
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&data);
            out.resize(out.len().next_multiple_of(4), 0);
        }
        let total = out.len() as u32;
        w32(&mut out, 0x18, total);
        out
    }

    #[test]
    fn w6_mesh_f16_rules_for_scopes_only_affected_containers() {
        use crate::emit::with_mesh_f16_intrinsic_sram;

        const S_ENDPGM: u32 = 0xBF81_0000;
        // VOP1 `v_cvt_f16_f32 v0, v0`: 0x7E00_1500 | 0x100 (src0=v0).
        const V_CVT_F16_F32: u32 = 0x7E00_1500 | 0x100;
        // MIMG with `d16 = 1` (w1 bit 31) and `image_load` (op 0): w0 = 0xF000_0100, w1 = 0x8000_0000.
        const MIMG_D16: [u32; 3] = [0xF000_0100, 0x8000_0000, S_ENDPGM];

        let untouched_cs = synthetic_container(HwStage::Cs, &[S_ENDPGM], None);
        let untouched_vs = synthetic_container(HwStage::Vs, &[S_ENDPGM], Some((FourCC::OSG1, 3)));
        let untouched_ps = synthetic_container(HwStage::Ps, &[S_ENDPGM], Some((FourCC::ISG1, 3)));

        crate::emit::with_load_vectorize_align(false, || {
            crate::emit::with_packed_shifts(false, || {
                crate::emit::with_fast_math(false, || {
                    for (label, c) in [
                        ("untouched_cs", &untouched_cs),
                        ("untouched_vs", &untouched_vs),
                        ("untouched_ps", &untouched_ps),
                    ] {
                        let off = with_mesh_f16_intrinsic_sram(false, || rules_for(c));
                        let on = with_mesh_f16_intrinsic_sram(true, || rules_for(c));
                        assert_eq!(off, NO_RULES, "{label} OFF should emit NO_RULES");
                        assert_eq!(off, on, "{label} must keep identical cache key across Mesh-F16");
                    }
                });
            });
        });

        let affected_cs_cvt = synthetic_container(HwStage::Cs, &[V_CVT_F16_F32, S_ENDPGM], None);
        let affected_cs_mimg_d16 = synthetic_container(HwStage::Cs, &MIMG_D16, None);
        let affected_ms_f32_sig = synthetic_container(HwStage::Ms, &[S_ENDPGM], Some((FourCC::OSG1, 3)));
        let coupled_vs_f16_sig = synthetic_container(HwStage::Vs, &[S_ENDPGM], Some((FourCC::OSG1, 6)));
        let coupled_ps_f16_sig = synthetic_container(HwStage::Ps, &[S_ENDPGM], Some((FourCC::ISG1, 6)));

        let ms_pack2 = include_bytes!("../../tests/mesh-fp16-io/ms-fp16-pack2.bin");
        let ps_pack2 = include_bytes!("../../tests/mesh-fp16-io/ps-fp16-pack2.bin");
        let vs_pack2 = include_bytes!("../../tests/mesh-fp16-io/vs-fp16-pack2.bin");
        let f16_rne = include_bytes!("../../tests/w6-f16-pack/f16_pack_rne.bin");
        let f16_rtz = include_bytes!("../../tests/w6-f16-pack/f16_pack_rtz.bin");

        for (label, c) in [
            ("cs_cvt_f16", affected_cs_cvt.as_slice()),
            ("cs_mimg_d16", affected_cs_mimg_d16.as_slice()),
            ("ms_f32_sig", affected_ms_f32_sig.as_slice()),
            ("vs_f16_sig", coupled_vs_f16_sig.as_slice()),
            ("ps_f16_sig", coupled_ps_f16_sig.as_slice()),
            ("ms-fp16-pack2", ms_pack2.as_slice()),
            ("ps-fp16-pack2", ps_pack2.as_slice()),
            ("vs-fp16-pack2", vs_pack2.as_slice()),
            ("f16_pack_rne", f16_rne.as_slice()),
            ("f16_pack_rtz", f16_rtz.as_slice()),
        ] {
            let off = with_mesh_f16_intrinsic_sram(false, || rules_for(c));
            let on = with_mesh_f16_intrinsic_sram(true, || rules_for(c));
            assert_ne!(off, on, "{label} must produce distinct cache key when Mesh-F16 flips");
        }

        // Negative cases: 16-bit system value (kind != 0) and PS OSG1 output are ignored by signature_with.
        let sv_ps = synthetic_container_with_kind(HwStage::Ps, &[S_ENDPGM], Some((FourCC::ISG1, 1, 6)));
        let osg_ps = synthetic_container_with_kind(HwStage::Ps, &[S_ENDPGM], Some((FourCC::OSG1, 0, 6)));
        // Pure 32-bit integer pack/unpack CS: `v_and_b32 v0, 0xffff, v0`; `v_lshl_or_b32 v0, v1, 16, v0`; `v_lshrrev_b32 v0, 16, v0`.
        let int_pack_cs = synthetic_container(
            HwStage::Cs,
            &[0x3600_00FF, 0x0000_FFFF, 0xD76F_0000, 0x0402_0101, 0x2200_0090, S_ENDPGM],
            None,
        );
        for (label, c) in [
            ("ps_sv_16", &sv_ps),
            ("ps_osg_16", &osg_ps),
            ("int_pack_cs", &int_pack_cs),
        ] {
            let off = with_mesh_f16_intrinsic_sram(false, || rules_for(c));
            let on = with_mesh_f16_intrinsic_sram(true, || rules_for(c));
            assert_eq!(off, on, "{label} must keep identical cache key across Mesh-F16");
        }
    }

    #[test]
    fn w6_mesh_f16_dxil_differs_implies_rules_for_differs() {
        use crate::emit::{translate, with_mesh_f16_intrinsic_sram};

        const S_ENDPGM: u32 = 0xBF81_0000;
        let untouched_cs = synthetic_container(HwStage::Cs, &[S_ENDPGM], None);
        // Pure 32-bit integer pack/unpack CS: `v_and_b32 v0, 0xffff, v0`; `v_lshlrev_b32 v1, 16, v1`; `v_or_b32 v0, v0, v1`; `v_lshrrev_b32 v0, 16, v0`.
        let int_pack_cs = synthetic_container(
            HwStage::Cs,
            &[0x3600_00FF, 0x0000_FFFF, 0x2402_0290, 0x3800_0300, 0x2200_0090, S_ENDPGM],
            None,
        );
        let sv_ps = synthetic_container_with_kind(HwStage::Ps, &[S_ENDPGM], Some((FourCC::ISG1, 1, 6)));
        let osg_ps = synthetic_container_with_kind(HwStage::Ps, &[S_ENDPGM], Some((FourCC::OSG1, 0, 6)));

        let corpus: Vec<(&str, &[u8])> = vec![
            ("untouched_cs", &untouched_cs),
            ("int_pack_cs", &int_pack_cs),
            ("ps_sv_16", &sv_ps),
            ("ps_osg_16", &osg_ps),
            ("ms-fp16-pack2", include_bytes!("../../tests/mesh-fp16-io/ms-fp16-pack2.bin")),
            ("ms-flat-mixed16", include_bytes!("../../tests/mesh-fp16-io/ms-flat-mixed16.bin")),
            ("ps-fp16-pack2", include_bytes!("../../tests/mesh-fp16-io/ps-fp16-pack2.bin")),
            ("ps-flat-mixed16", include_bytes!("../../tests/mesh-fp16-io/ps-flat-mixed16.bin")),
            ("ps-unread-fp16", include_bytes!("../../tests/mesh-fp16-io/ps-unread-fp16.bin")),
            ("vs-fp16-pack2", include_bytes!("../../tests/mesh-fp16-io/vs-fp16-pack2.bin")),
            ("f16_pack_rne", include_bytes!("../../tests/w6-f16-pack/f16_pack_rne.bin")),
            ("f16_pack_rtz", include_bytes!("../../tests/w6-f16-pack/f16_pack_rtz.bin")),
        ];

        for (label, c) in corpus {
            let off_dxil = with_mesh_f16_intrinsic_sram(false, || translate(c)).expect(label).dxil;
            let on_dxil = with_mesh_f16_intrinsic_sram(true, || translate(c)).expect(label).dxil;
            let off_key = with_mesh_f16_intrinsic_sram(false, || rules_for(c));
            let on_key = with_mesh_f16_intrinsic_sram(true, || rules_for(c));
            if off_dxil != on_dxil {
                assert_ne!(off_key, on_key, "{label}: DXIL changed under W6=1 but rules_for stayed equal");
            }
        }
        // Explicitly assert the untouched/negative cases stay byte-identical in both DXIL and rules_for.
        for (label, c) in [
            ("untouched_cs", &untouched_cs),
            ("int_pack_cs", &int_pack_cs),
            ("ps_sv_16", &sv_ps),
            ("ps_osg_16", &osg_ps),
        ] {
            let off_dxil = with_mesh_f16_intrinsic_sram(false, || translate(c)).expect(label).dxil;
            let on_dxil = with_mesh_f16_intrinsic_sram(true, || translate(c)).expect(label).dxil;
            assert_eq!(off_dxil, on_dxil, "{label}: DXIL must be identical across W6=0/1");
        }
    }
}

#[cfg(test)]
mod w7_cache_scoping_tests {
    use crate::emit::with_fast_math;

    #[test]
    fn e3_leaves_cluster_lights_wave_wide_made_and_local_waves_as_they_are() {
        use crate::native::HwStage;
        let gate = super::super::e3_gate;
        assert_eq!(rule_of(0xd3e5_b737_ea7c_c150), Some(Rule::WaveWideMade));
        assert!(e3_excluded(0xd3e5_b737_ea7c_c150));
        assert!(!gate(HwStage::Cs, true, true, 0xd3e5_b737_ea7c_c150));
        let made: Vec<u64> = WHOLE.iter().filter(|e| e.1 == Rule::WaveWideMade).map(|e| e.0).collect();
        let local: Vec<u64> = WHOLE.iter().filter(|e| e.1 == Rule::LocalWaves).map(|e| e.0).collect();
        assert!(!made.is_empty());
        assert!(local.contains(&0x1aa2_47ed_3653_b616));
        for &h in made.iter().chain(&local).chain(STRIPPED_GONE) {
            assert!(e3_excluded(h), "{h:016x}");
            assert!(!gate(HwStage::Cs, true, true, h), "{h:016x}");
        }
        let unlisted = (1u64..).find(|&h| rule_of(h).is_none() && !stripped_gone_of(h)).unwrap();
        assert!(gate(HwStage::Cs, true, true, unlisted));
        for &h in WHOLE.iter().filter(|e| !matches!(e.1, Rule::WaveWideMade | Rule::LocalWaves)).map(|e| &e.0) {
            if !stripped_gone_of(h) && h != 0xd3e5_b737_ea7c_c150 {
                assert!(gate(HwStage::Cs, true, true, h), "{h:016x}");
            }
        }
        for stage in [HwStage::Ls, HwStage::Hs, HwStage::Es, HwStage::Gs, HwStage::Vs, HwStage::Ps, HwStage::Ms] {
            assert!(!gate(stage, true, true, unlisted), "{stage:?}");
        }
        assert!(!gate(HwStage::Cs, false, true, unlisted));
        assert!(!gate(HwStage::Cs, true, false, unlisted));
    }

    use super::*;
    use crate::emit::{
        translate, with_cs_barrier_tgsm, with_mesh_alloc_v2, with_mesh_fp16_io,
        with_rayquery_dead_lds, with_t253_bypass, with_w5_e2_lds_preload,
        with_w5_e3_stripped_gone, with_w5_wave_id_fast,
    };

    pub(super) fn with_wave32<R>(on: bool, f: impl FnOnce() -> R) -> R {
        struct Guard(Option<bool>);
        impl Drop for Guard {
            fn drop(&mut self) {
                crate::emit::lower::TEST_HOST_WAVE32.set(self.0);
            }
        }
        let prev = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(on));
        let _g = Guard(prev);
        f()
    }

    #[test]
    fn w7_solo_toggles_dxil_differs_implies_rules_for_differs_and_untouched_stay_identical() {
        const S_ENDPGM: u32 = 0xBF81_0000;
        let trivial_cs = w6_cache_scoping_tests::synthetic_container(HwStage::Cs, &[S_ENDPGM], None);
        let mut corpus: Vec<(String, Vec<u8>)> = vec![
            ("trivial_cs".into(), trivial_cs),
            ("dead_lds_cs".into(), include_bytes!("../../tests/rayquery-dead-lds/dead_lds_cs.bin").to_vec()),
            ("sparse_lds_cs".into(), include_bytes!("../../tests/rayquery-dead-lds/sparse_lds_cs.bin").to_vec()),
            ("bounded_or_lds_cs".into(), include_bytes!("../../tests/rayquery-dead-lds/bounded_or_lds_cs.bin").to_vec()),
            ("ms-fp16-pack2".into(), include_bytes!("../../tests/mesh-fp16-io/ms-fp16-pack2.bin").to_vec()),
            ("ps-fp16-pack2".into(), include_bytes!("../../tests/mesh-fp16-io/ps-fp16-pack2.bin").to_vec()),
            ("vs-fp16-pack2".into(), include_bytes!("../../tests/mesh-fp16-io/vs-fp16-pack2.bin").to_vec()),
        ];
        if let Some(root) = std::env::var_os("LARP_ORACLE_DIR").map(std::path::PathBuf::from) {
            for sub in ["shaders", "mesh-shaders"] {
                if let Ok(entries) = std::fs::read_dir(root.join(sub)) {
                    for e in entries.flatten() {
                        let p = e.path();
                        if p.extension().and_then(|s| s.to_str()).is_some_and(|x| x == "bin" || x == "dxbc") {
                            corpus.push((p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap()));
                        }
                    }
                }
            }
        }
        with_wave32(true, || {
            type T = fn(bool, &dyn Fn() -> Result<crate::emit::HostShader, crate::ShaderError>) -> Result<crate::emit::HostShader, crate::ShaderError>;
            type K = fn(bool, &dyn Fn() -> [u8; 32]) -> [u8; 32];
            let toggles: [(&str, T, K); 9] = [
                ("W5-RAYQUERY-DEAD-LDS", |on, f| with_rayquery_dead_lds(on, f), |on, f| with_rayquery_dead_lds(on, f)),
                ("W5-T253-BYPASS", |on, f| with_t253_bypass(on, f), |on, f| with_t253_bypass(on, f)),
                ("W5-WAVE-ID-FAST", |on, f| with_w5_wave_id_fast(on, f), |on, f| with_w5_wave_id_fast(on, f)),
                ("W5-E2-LDS-PRELOAD", |on, f| with_w5_e2_lds_preload(on, f), |on, f| with_w5_e2_lds_preload(on, f)),
                ("W5-E3-STRIPPED-GONE", |on, f| with_w5_e3_stripped_gone(on, f), |on, f| with_w5_e3_stripped_gone(on, f)),
                ("W5-MESH-ALLOC-V2", |on, f| with_mesh_alloc_v2(on, f), |on, f| with_mesh_alloc_v2(on, f)),
                ("W4-MESH-FP16-IO", |on, f| with_mesh_fp16_io(on, f), |on, f| with_mesh_fp16_io(on, f)),
                ("W4-FAST-MATH", |on, f| with_fast_math(on, f), |on, f| with_fast_math(on, f)),
                ("W7-CS-BARRIER-TGSM", |on, f| with_cs_barrier_tgsm(on, f), |on, f| with_cs_barrier_tgsm(on, f)),
            ];
            for (name, run_t, run_k) in toggles {
                let mut any_unchanged = false;
                for (label, c) in &corpus {
                    let off_k = run_k(false, &|| rules_for(c));
                    let on_k = run_k(true, &|| rules_for(c));
                    let Ok(off_h) = run_t(false, &|| translate(c)) else { continue };
                    let Ok(on_h) = run_t(true, &|| translate(c)) else { continue };
                    if off_k == on_k {
                        any_unchanged = true;
                        assert_eq!(off_h.dxil, on_h.dxil, "{name} on {label}: rules_for omitted tag but DXIL changed");
                    }
                }
                assert!(any_unchanged, "{name}: must leave unaffected shaders unkeyed");
            }
        });
    }

    #[test]
    fn w4_load_vectorize_align_is_default_on_and_keys_every_program_while_on() {
        let ms = include_bytes!("../../tests/mesh-fp16-io/ms-fp16-pack2.bin");
        let cs = include_bytes!("../../tests/rayquery-dead-lds/dead_lds_cs.bin");
        assert!(crate::emit::load_vectorize_align_enabled());
        for program in [&ms[..], &cs[..]] {
            let on = crate::emit::with_load_vectorize_align(true, || rules_for(program));
            assert_eq!(on, rules_for(program));
            assert_ne!(crate::emit::with_load_vectorize_align(false, || rules_for(program)), on);
        }
    }

    #[test]
    fn w7_cs_barrier_tgsm_is_default_off_and_keys_only_cs_with_barrier_and_uav_write() {
        const S_BARRIER: u32 = 0xBF8A_0000;
        const S_ENDPGM: u32 = 0xBF81_0000;
        const BUF_STORE_W0: u32 = 0x38 << 26 | 0x1C << 18;
        const BUF_STORE_W1: u32 = 0x80 << 24 | (8 >> 2) << 16;

        let barrier_no_uav = w6_cache_scoping_tests::synthetic_container(
            HwStage::Cs,
            &[S_BARRIER, S_ENDPGM],
            None,
        );
        let barrier_with_uav = w6_cache_scoping_tests::synthetic_container(
            HwStage::Cs,
            &[BUF_STORE_W0, BUF_STORE_W1, S_BARRIER, S_ENDPGM],
            None,
        );
        let ps_barrier = w6_cache_scoping_tests::synthetic_container(
            HwStage::Ps,
            &[BUF_STORE_W0, BUF_STORE_W1, S_BARRIER, S_ENDPGM],
            None,
        );

        crate::emit::with_load_vectorize_align(false, || {
            crate::emit::with_packed_shifts(false, || {
                assert_eq!(with_cs_barrier_tgsm(false, || rules_for(&barrier_no_uav)), NO_RULES);
                assert_eq!(with_cs_barrier_tgsm(false, || rules_for(&barrier_with_uav)), NO_RULES);
                assert_eq!(with_cs_barrier_tgsm(false, || rules_for(&ps_barrier)), NO_RULES);

                assert_eq!(with_cs_barrier_tgsm(true, || rules_for(&barrier_no_uav)), NO_RULES);
                assert_eq!(with_cs_barrier_tgsm(true, || rules_for(&ps_barrier)), NO_RULES);
                assert_ne!(with_cs_barrier_tgsm(true, || rules_for(&barrier_with_uav)), NO_RULES);
            });
        });

        let dead_lds = include_bytes!("../../tests/rayquery-dead-lds/dead_lds_cs.bin");
        let off_dxil = with_cs_barrier_tgsm(false, || translate(dead_lds)).unwrap().dxil;
        let on_dxil = with_cs_barrier_tgsm(true, || translate(dead_lds)).unwrap().dxil;
        let off_key = with_cs_barrier_tgsm(false, || rules_for(dead_lds));
        let on_key = with_cs_barrier_tgsm(true, || rules_for(dead_lds));
        assert_eq!(off_dxil, on_dxil, "dead_lds_cs without UAV+barrier stays identical");
        assert_eq!(off_key, on_key, "dead_lds_cs without UAV+barrier stays unkeyed");
    }

    #[test]
    fn linear_shadow_atlas_b_targets_both_screenspace_writers_only_when_on() {
        for hash in [0xeb9a_057a_81d1_8c42, 0xe6ac_855a_4cdd_b16d] {
            assert_eq!(super::super::with_w10_pr3854(true, || lowering_of(hash)).linear_shadow_atlas_b, Some((5, 88)));
            assert_eq!(super::super::with_w10_pr3854(false, || lowering_of(hash)), lowering_of(0));
        }
        assert_eq!(super::super::with_w10_pr3854(true, || lowering_of(0)).linear_shadow_atlas_b, None);

        let digest_of = |l: Lowering| {
            let mut f = Feed(blake3::Hasher::new());
            feed_lowering(l, &mut f);
            *f.0.finalize().as_bytes()
        };
        let base = digest_of(Lowering::default());
        let atlas_b = digest_of(Lowering { linear_shadow_atlas_b: Some((5, 88)), ..Lowering::default() });
        let uint_buf = digest_of(Lowering { uint_buffer: Some((5, 88)), ..Lowering::default() });
        let other_place = digest_of(Lowering { linear_shadow_atlas_b: Some((5, 80)), ..Lowering::default() });
        assert_ne!(atlas_b, base);
        assert_ne!(atlas_b, uint_buf);
        assert_ne!(atlas_b, other_place);
        assert_ne!(atlas_b, NO_RULES);
    }
}

#[cfg(test)]
mod w10_cache_scoping_tests {
    use super::*;
    use crate::emit::{
        with_w10_mesh_dyn_counts, with_w10_pr3260, with_w10_pr3510, with_w10_pr3825, with_w10_pr3854,
        with_w10_pr3883, with_w10_pr3887, with_w10_pr3908,
    };
    use crate::native::{ComputeIo, StageIo};
    use w7_cache_scoping_tests::with_wave32;

    const S_ENDPGM: u32 = 0xBF81_0000;

    type With = fn(bool, &dyn Fn() -> Option<[u8; 32]>) -> Option<[u8; 32]>;

    const TOGGLES: [(&str, With); 8] = [
        ("W10-PR3260", |on, f| with_w10_pr3260(on, f)),
        ("W10-PR3854-LINEAR-ATLAS", |on, f| with_w10_pr3854(on, f)),
        ("W10-MESH-DYN-COUNTS", |on, f| with_w10_mesh_dyn_counts(on, f)),
        ("W10-PR3908", |on, f| with_w10_pr3908(on, f)),
        ("W10-PR3510", |on, f| with_w10_pr3510(on, f)),
        ("W10-PR3883", |on, f| with_w10_pr3883(on, f)),
        ("W10-PR3887", |on, f| with_w10_pr3887(on, f)),
        ("W10-PR3825", |on, f| with_w10_pr3825(on, f)),
    ];

    fn all_off(f: &dyn Fn() -> Option<[u8; 32]>) -> Option<[u8; 32]> {
        crate::emit::with_load_vectorize_align(false, || {
            crate::emit::with_packed_shifts(false, || {
                TOGGLES.iter().fold(Box::new(|| f()) as Box<dyn Fn() -> Option<[u8; 32]>>, |inner, &(_, with)| {
                    Box::new(move || with(false, &*inner))
                })()
            })
        })
    }

    fn key(c: &Container, p: &NativeProgram) -> Option<[u8; 32]> {
        let mut f = Feed(blake3::Hasher::new());
        feed_translator_toggles(c, p, &mut f).then(|| *f.0.finalize().as_bytes())
    }

    fn program(stage: HwStage, wave64: bool, io: StageIo) -> NativeProgram {
        NativeProgram {
            stage,
            wave64,
            vgprs: 8,
            layout: Vec::new(),
            used: Vec::new(),
            io,
            code: S_ENDPGM.to_le_bytes().to_vec(),
        }
    }

    fn ps(cb_shader_mask: u32) -> NativeProgram {
        program(
            HwStage::Ps,
            false,
            StageIo::Ps { inputs: Vec::new(), input_addr: 0, db_shader_control: 0, cb_shader_mask, patches: Vec::new() },
        )
    }

    fn cs(wave64: bool) -> NativeProgram {
        program(HwStage::Cs, wave64, StageIo::Cs(ComputeIo { rsrc2: 0, threads: [64, 1, 1] }))
    }

    #[test]
    fn w10_toggles_move_only_the_keys_of_programs_they_can_change() {
        let trivial = w6_cache_scoping_tests::synthetic_container(HwStage::Cs, &[S_ENDPGM], None);
        let c = Container::parse(&trivial).unwrap();
        let ms_bin = include_bytes!("../../tests/mesh-fp16-io/ms-fp16-pack2.bin");
        let ms_c = Container::parse(ms_bin).unwrap();
        let ms = super::super::translated_program(&ms_c).unwrap();
        assert_eq!(ms.stage, HwStage::Ms);
        let programs: [(&str, &Container, NativeProgram); 7] = [
            ("ps rows 0 and 2", &c, ps(0x0f0f)),
            ("ps rows 1..3", &c, ps(0xfff0)),
            ("ps rows 0..1", &c, ps(0x00ff)),
            ("ps no color", &c, ps(0)),
            ("cs wave64", &c, cs(true)),
            ("cs wave32", &c, cs(false)),
            ("ms", &ms_c, ms),
        ];
        let expect: [(&str, bool, &[&str]); 9] = [
            ("W10-PR3260", true, &["ps rows 0 and 2", "ps rows 1..3"]),
            ("W10-PR3854-LINEAR-ATLAS", true, &[]),
            ("W10-MESH-DYN-COUNTS", true, &["ms"]),
            ("W10-PR3908", true, &["cs wave64"]),
            ("W10-PR3908", false, &[]),
            ("W10-PR3510", true, &["ps rows 0 and 2", "ps rows 1..3", "ps rows 0..1", "ps no color", "cs wave64", "cs wave32", "ms"]),
            ("W10-PR3883", true, &["ps rows 0 and 2", "ps rows 1..3", "ps rows 0..1", "ps no color", "cs wave64", "cs wave32", "ms"]),
            ("W10-PR3887", true, &["ps rows 0 and 2", "ps rows 1..3", "ps rows 0..1", "ps no color", "cs wave64", "cs wave32", "ms"]),
            ("W10-PR3825", true, &["ps rows 0 and 2", "ps rows 1..3", "ps rows 0..1", "ps no color", "cs wave64", "cs wave32", "ms"]),
        ];
        let mut seen: Vec<(&str, [u8; 32])> = Vec::new();
        for (name, wave32, keyed) in expect {
            let with = TOGGLES.iter().find(|t| t.0 == name).unwrap().1;
            with_wave32(wave32, || {
                for (label, c, p) in &programs {
                    assert_eq!(all_off(&|| key(c, p)), None, "{label} with every W10 toggle off");
                    let on = all_off(&|| with(true, &|| key(c, p)));
                    assert_eq!(on.is_some(), keyed.contains(label), "{name} on {label} (host wave32 {wave32})");
                    if let Some(k) = on {
                        assert!(!seen.contains(&(label, k)), "{name} on {label} shares a key with another toggle");
                        seen.push((label, k));
                    }
                }
            });
        }
        assert!(super::super::w10_pr3260_enabled());
        assert_ne!(key(&c, &ps(0x0f0f)), key(&c, &ps(0x00ff)));
        crate::emit::with_load_vectorize_align(false, || {
            crate::emit::with_packed_shifts(false, || {
                assert!(key(&c, &ps(0x0f0f)).is_some());
                assert_eq!(key(&c, &ps(0x00ff)), None);
            });
        });
    }

    #[test]
    fn w10_pr3854_keys_only_the_two_screenspace_shadow_writers() {
        for h in [0xeb9a_057a_81d1_8c42, 0xe6ac_855a_4cdd_b16d] {
            assert!(w10_pr3854_applies(h), "{h:016x}");
        }
        for h in [0, 0xeb9a_057a_81d1_8c43, 0xe6ac_855a_4cdd_b16c, 0x9991_e29f_eaa2_6e3e] {
            assert!(!w10_pr3854_applies(h), "{h:016x}");
        }
    }
}
