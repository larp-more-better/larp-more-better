//! A scalar register compared with zero holds either one number for the wave (every running
//! lane takes the branch, or none) or a lane mask (each lane goes by its own bit), whatever the
//! register held on the path around the block that wrote it.

use std::collections::HashMap;

use larp_shader::dxbc::Container;
use larp_shader::gfx10::{Fields, NULL, Operand};
use larp_shader::ir::{self, EXEC, Exit, Inst, Program, Reg, Value};
use larp_shader::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use larp_shader::structure::{self, Atom, Bool, LaneExit, Structured};
use larp_shader::{emit, io, resource};

const LANES: u32 = 32;
const ALL: u32 = u32::MAX;
const NONE: u32 = 0;

const VCC_LO: u32 = 106;
const EXEC_LO: u32 = 126;
const ZERO: u32 = 128;
/// The register under test.
const N: u32 = 20;
const SAVED: u32 = 21;

const S_CMP_EQ_U32: u32 = 0x06;
const S_CMP_LG_U32: u32 = 0x07;
const S_CBRANCH_SCC0: u32 = 0x04;
const S_CBRANCH_SCC1: u32 = 0x05;
const S_CBRANCH_EXECZ: u32 = 0x08;
const V_CMP_GT_U32: u32 = 0xC4;
const V_CMP_LE_U32: u32 = 0xC3;

fn s_mov_b32(dst: u32, src: u32) -> u32 {
    0xBE80_0000 | dst << 16 | 0x03 << 8 | src
}

fn s_and_saveexec_b32(dst: u32, src: u32) -> u32 {
    0xBE80_0000 | dst << 16 | 0x3C << 8 | src
}

fn s_and_b32(dst: u32, a: u32, b: u32) -> u32 {
    0x8000_0000 | 0x0E << 23 | dst << 16 | b << 8 | a
}

/// The low byte of `src`.
fn s_bfe_u32_byte(dst: u32, src: u32) -> [u32; 2] {
    [
        0x8000_0000 | 0x27 << 23 | dst << 16 | 0xFF << 8 | src,
        8 << 16,
    ]
}

fn sopc(opcode: u32, a: u32, b: u32) -> u32 {
    0xBF00_0000 | opcode << 16 | b << 8 | a
}

fn sopp(opcode: u32, words_over: usize) -> u32 {
    0xBF80_0000 | opcode << 16 | words_over as u32
}

fn smem(opcode: u32, dst: u32, base: u32, offset: u32) -> [u32; 2] {
    [
        0x3D << 26 | opcode << 18 | dst << 6 | base >> 1,
        125 << 25 | offset,
    ]
}

/// `v_cmp_<opcode> s<dst>, s<src>, v0`, v0 being the lane's number.
fn v_cmp_v0(opcode: u32, dst: u32, src: u32) -> [u32; 2] {
    [0xD400_0000 | opcode << 16 | dst, 256 << 9 | src]
}

/// The user SGPRs s0-s3 and the dword the constant buffer holds.
#[derive(Clone, Copy, Default)]
struct Inputs {
    /// s0: lanes below it run the block before the join.
    in_block: u32,
    /// s1: the number `s_bfe_u32` reads.
    number: u32,
    /// s2 and s3: limits of the lane masks.
    limits: [u32; 2],
    /// The number `s_buffer_load_dword` reads.
    loaded: u32,
}

/// `before`, then `inside` for the lanes below s0 (a wave without one skips it), then all lanes
/// again, `test`, and a store the branch `skip` (an SOPP opcode) goes past.
fn joined(before: &[u32], inside: &[u32], test: &[u32], skip: u32, narrow: &[u32]) -> Vec<u32> {
    let store = [
        0x7E02_0281, // v_mov_b32 v1, 1
        0x3404_0082, // v_lshlrev_b32 v2, 2, v0
        0x38 << 26 | 0x1C << 18 | 1 << 12,
        0x80 << 24 | (8 >> 2) << 16 | 1 << 8 | 2, // buffer_store_dword v1, v2, s[8:11], 0 offen
    ];
    let mut words = vec![s_mov_b32(5, ZERO)];
    words.extend(smem(0x02, 8, 4, 0));
    words.extend(smem(0x02, 12, 4, 16));
    words.extend_from_slice(before);
    words.extend(v_cmp_v0(V_CMP_GT_U32, VCC_LO, 0));
    words.push(s_and_saveexec_b32(SAVED, VCC_LO));
    words.push(sopp(S_CBRANCH_EXECZ, inside.len()));
    words.extend_from_slice(inside);
    words.push(s_mov_b32(EXEC_LO, SAVED));
    words.extend_from_slice(test);
    words.push(sopp(skip, narrow.len() + store.len()));
    words.extend_from_slice(narrow);
    words.extend_from_slice(&store);
    words.push(0xBF81_0000); // s_endpgm
    words
}

fn native(words: &[u32]) -> NativeProgram {
    let view = |kind, table_offset_dwords| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords,
        lower_bound: 0,
        stride: 0,
        dwords: 4,
        user_data: 4,
        slot: 1,
    };
    let param = |root, sgprs, user_data, slot| RootParam {
        root,
        table_offset_dwords: 0,
        sgprs,
        base_register: 0,
        user_data,
        slot,
    };
    NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 4,
        layout: vec![
            param(RootType::Constants, 4, 0, 0),
            param(RootType::Table, 1, 4, 1),
        ],
        used: vec![view(ResourceType::Uav, 0), view(ResourceType::Cbv, 4)],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1,
            threads: [LANES, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

struct Translated {
    program: Program,
    structured: Structured,
    dxil: Vec<u8>,
}

fn translate(what: &str, words: &[u32]) -> Translated {
    let native = native(words);
    let program = ir::build(&native.code, native.wave64, native.vgprs)
        .unwrap_or_else(|e| panic!("{what}: ir::build: {e}"));
    let structured =
        structure::structure(&program).unwrap_or_else(|e| panic!("{what}: structure: {e}"));
    let res = resource::track(&program, &native.layout, native.stage, Some(&structured))
        .unwrap_or_else(|e| panic!("{what}: resource::track: {e}"));
    let io = io::raise(&program, &native).unwrap_or_else(|e| panic!("{what}: io::raise: {e}"));
    let container = Container {
        digest: [0; 16],
        version: (0, 0),
        size: 0,
        parts: Vec::new(),
        raw: &[],
    };
    let shader = emit::emit(&container, &native, &program, &structured, &io, &res)
        .unwrap_or_else(|e| panic!("{what}: emit: {e}"));
    if let Ok(mut validator) =
        emit::validator::Validator::load(emit::validator::Validator::default_path().as_deref())
    {
        let mut copy = shader.dxil.clone();
        validator
            .validate(&mut copy)
            .unwrap_or_else(|e| panic!("{what}: DXIL validation: {e}"));
    }
    Translated {
        program,
        structured,
        dxil: shader.dxil,
    }
}

/// The register values of one wave of 32 lanes as the console runs the program.
#[derive(Default)]
struct Wave {
    scalars: HashMap<Value, u32>,
    /// Compare results before the EXEC mask, by the value written.
    compares: HashMap<Value, u32>,
}

impl Wave {
    fn run(program: &Program, inputs: Inputs) -> Wave {
        let mut wave = Wave::default();
        for &(reg, value) in &program.inputs {
            let initial = match reg {
                Reg::S(0) => inputs.in_block,
                Reg::S(1) => inputs.number,
                Reg::S(2) => inputs.limits[0],
                Reg::S(3) => inputs.limits[1],
                Reg::S(EXEC) => ALL,
                _ => 0,
            };
            wave.scalars.insert(value, initial);
        }
        let (mut from, mut at) = (None, 0);
        loop {
            let block = &program.blocks[at];
            if let Some(from) = from {
                let edge = edge(program, from, at);
                let joined: Vec<_> = block
                    .phis
                    .iter()
                    .filter_map(|phi| Some((phi.value, *wave.scalars.get(&phi.args[edge])?)))
                    .collect();
                wave.scalars.extend(joined);
            }
            for inst in &block.insts {
                wave.step(inst, inputs);
            }
            let next = match block.exit {
                Exit::Jump(to) => to,
                Exit::Branch { taken, not_taken } => {
                    if wave.takes(block.insts.last().expect("a branch")) {
                        taken
                    } else {
                        not_taken
                    }
                }
                Exit::End => return wave,
                Exit::Indirect => panic!("no indirect exit in these programs"),
            };
            (from, at) = (Some(at), next);
        }
    }

    fn scalar(&self, value: Value) -> u32 {
        *self
            .scalars
            .get(&value)
            .unwrap_or_else(|| panic!("{value:?} was not computed by the wave"))
    }

    fn operand(&self, inst: &Inst, operand: Operand) -> u32 {
        match operand {
            Operand::Scalar { code: NULL, .. } => 0,
            Operand::Scalar { code, .. } => {
                self.scalar(inst.read(Reg::S(code)).expect("a scalar source"))
            }
            Operand::Const(code @ 128..=192) => u32::from(code) - 128,
            Operand::Literal(literal) => literal,
            other => panic!("operand {other:?} of {}", inst.name()),
        }
    }

    fn step(&mut self, inst: &Inst, inputs: Inputs) {
        let exec = |wave: &Wave| wave.scalar(inst.read(Reg::S(EXEC)).expect("EXEC"));
        let name = inst.name();
        let sop = |wave: &Wave| -> Vec<u32> {
            match &inst.fields {
                Fields::Sop { src, .. } => src.iter().map(|&s| wave.operand(inst, s)).collect(),
                other => panic!("{name} decoded as {other:?}"),
            }
        };
        let mut scc = None;
        let result = match name {
            "s_mov_b32" => sop(self)[0],
            "s_and_b32" => {
                let src = sop(self);
                scc = Some(src[0] & src[1] != 0);
                src[0] & src[1]
            }
            "s_bfe_u32" => {
                let src = sop(self);
                let (offset, width) = (src[1] & 31, src[1] >> 16 & 0x7F);
                let field = u64::from(src[0] >> offset) & ((1 << width) - 1);
                scc = Some(field != 0);
                field as u32
            }
            "s_and_saveexec_b32" => {
                let old = exec(self);
                let new = old & sop(self)[0];
                for &(reg, value) in &inst.writes {
                    let written = match reg {
                        Reg::Scc => u32::from(new != 0),
                        Reg::S(EXEC) => new,
                        _ => old,
                    };
                    self.scalars.insert(value, written);
                }
                return;
            }
            "s_cmp_eq_u32" | "s_cmp_lg_u32" => {
                let src = sop(self);
                scc = Some((src[0] == src[1]) == (name == "s_cmp_eq_u32"));
                0
            }
            "s_buffer_load_dword" => inputs.loaded,
            "v_cmp_gt_u32" | "v_cmp_le_u32" => {
                let Fields::Valu(valu) = &inst.fields else {
                    panic!("{name} decoded as {:?}", inst.fields)
                };
                assert_eq!(valu.src[1], Operand::Vector { reg: 0, dwords: 1 });
                let limit = self.operand(inst, valu.src[0]);
                let bits = lanes_where(|lane| (limit > lane) == (name == "v_cmp_gt_u32"));
                let written = bits & exec(self);
                for &(_, value) in &inst.writes {
                    self.compares.insert(value, bits);
                }
                written
            }
            "s_load_dwordx4" => 0,
            _ if name.starts_with("s_cbranch") => return,
            "v_mov_b32" | "v_lshlrev_b32" | "buffer_store_dword" | "s_endpgm" => return,
            other => panic!("the wave does not know {other}"),
        };
        for &(reg, value) in &inst.writes {
            let written = match reg {
                Reg::Scc => u32::from(scc.expect("an SCC result")),
                _ => result,
            };
            self.scalars.insert(value, written);
        }
    }

    fn takes(&self, branch: &Inst) -> bool {
        let read = |reg| self.scalar(branch.read(reg).expect("the branch's source"));
        match branch.name() {
            "s_cbranch_execz" => read(Reg::S(EXEC)) == 0,
            "s_cbranch_scc0" => read(Reg::Scc) == 0,
            "s_cbranch_scc1" => read(Reg::Scc) != 0,
            other => panic!("the wave does not know {other}"),
        }
    }
}

fn edge(program: &Program, from: usize, to: usize) -> usize {
    program.blocks[to]
        .preds
        .iter()
        .position(|&p| p == from)
        .expect("a predecessor")
}

fn lanes_where(holds: impl Fn(u32) -> bool) -> u32 {
    (0..LANES)
        .filter(|&lane| holds(lane))
        .fold(0, |mask, lane| mask | 1 << lane)
}

/// One lane's way through the structured program.
struct Lane<'a> {
    lane: u32,
    wave: &'a Wave,
    structured: &'a Structured,
    /// The lane's bit of each mask joined at a block it entered.
    joined: HashMap<Value, bool>,
}

impl Lane<'_> {
    fn atom(&self, atom: Atom) -> bool {
        let bit = |mask: u32| mask >> self.lane & 1 != 0;
        match atom {
            Atom::Uniform(scc) => self.wave.scalar(scc) != 0,
            Atom::Opaque(low, _) => bit(self.wave.scalar(low)),
            Atom::Lane(value) => bit(*self
                .wave
                .compares
                .get(&value)
                .unwrap_or_else(|| panic!("{value:?} is no compare the wave ran"))),
            Atom::Phi(value) => *self
                .joined
                .get(&value)
                .unwrap_or_else(|| panic!("lane {} did not join {value:?}", self.lane)),
            Atom::Constant(mask) => bit(mask as u32),
            Atom::Quad(_) | Atom::QuadLive(_) => panic!("no quads in a compute program"),
        }
    }

    fn holds(&self, mut condition: Bool) -> bool {
        while let Some((atom, low, high)) = self.structured.bools.node(condition) {
            condition = if self.atom(atom) { high } else { low };
        }
        condition == Bool::TRUE
    }

    /// Whether the lane runs the program's store.
    fn stores(&mut self, program: &Program) -> bool {
        let (mut stored, mut at) = (false, 0);
        loop {
            assert!(
                self.holds(self.structured.reach[at]),
                "lane {} enters block {at} against its `reach`",
                self.lane
            );
            for (index, inst) in program.blocks[at].insts.iter().enumerate() {
                if inst.name() == "buffer_store_dword" {
                    stored |= self.structured.guards[at][index].is_none_or(|g| self.holds(g));
                }
            }
            let next = match self.structured.exits[at] {
                LaneExit::Jump(to) => to,
                LaneExit::Branch {
                    when,
                    taken,
                    not_taken,
                } => {
                    if self.holds(when) {
                        taken
                    } else {
                        not_taken
                    }
                }
                LaneExit::End => return stored,
                LaneExit::Indirect => panic!("no indirect exit in these programs"),
            };
            let edge = edge(program, at, next);
            let joined: Vec<_> = program.blocks[next]
                .phis
                .iter()
                .filter_map(|phi| {
                    let bits = self.structured.phi_masks.get(&phi.value)?;
                    Some((phi.value, self.holds(bits[edge])))
                })
                .collect();
            self.joined.extend(joined);
            at = next;
        }
    }
}

fn working_lanes(translated: &Translated, inputs: Inputs) -> u32 {
    let wave = Wave::run(&translated.program, inputs);
    lanes_where(|lane| {
        Lane {
            lane,
            wave: &wave,
            structured: &translated.structured,
            joined: HashMap::new(),
        }
        .stores(&translated.program)
    })
}

fn named(lanes: u32) -> String {
    match lanes {
        NONE => "no lane".into(),
        ALL => "all 32 lanes".into(),
        _ => {
            let list: Vec<_> = (0..LANES)
                .filter(|lane| lanes >> lane & 1 != 0)
                .map(|lane| lane.to_string())
                .collect();
            format!("lanes [{}]", list.join(", "))
        }
    }
}

/// Every case whose working lanes are not the expected ones.
#[derive(Default)]
struct Wrong(Vec<String>);

impl Wrong {
    fn check(&mut self, what: &str, translated: &Translated, inputs: Inputs, expected: u32) {
        let did = working_lanes(translated, inputs);
        if did != expected {
            self.0.push(format!(
                "{what}: {} did the work, {} should have",
                named(did),
                named(expected)
            ));
        }
    }

    fn none(self) {
        assert!(self.0.is_empty(), "\n{}", self.0.join("\n"));
    }
}

#[derive(Clone, Copy)]
enum Source {
    Bfe,
    BufferLoad,
}

impl Source {
    fn write(self) -> [u32; 2] {
        match self {
            Source::Bfe => s_bfe_u32_byte(N, 1),
            Source::BufferLoad => smem(0x08, N, 12, 0),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Source::Bfe => "s_bfe_u32",
            Source::BufferLoad => "s_buffer_load_dword",
        }
    }
}

/// How sN is compared with zero, and the branch past the work.
#[derive(Clone, Copy)]
struct Test {
    name: &'static str,
    compare: u32,
    skip: u32,
    /// The work is for a number other than zero (`false`: for zero).
    works_on_nonzero: bool,
}

fn eq_scc1() -> Test {
    Test {
        name: "s_cmp_eq_u32 sN, 0; s_cbranch_scc1",
        compare: sopc(S_CMP_EQ_U32, N, ZERO),
        skip: S_CBRANCH_SCC1,
        works_on_nonzero: true,
    }
}

fn lg_tests() -> [Test; 2] {
    let compare = sopc(S_CMP_LG_U32, N, ZERO);
    [
        Test {
            name: "s_cmp_lg_u32 sN, 0; s_cbranch_scc0",
            compare,
            skip: S_CBRANCH_SCC0,
            works_on_nonzero: true,
        },
        Test {
            name: "s_cmp_lg_u32 sN, 0; s_cbranch_scc1",
            compare,
            skip: S_CBRANCH_SCC1,
            works_on_nonzero: false,
        },
    ]
}

fn zero_first_tests() -> [Test; 2] {
    [
        Test {
            name: "s_cmp_eq_u32 0, sN; s_cbranch_scc1",
            compare: sopc(S_CMP_EQ_U32, ZERO, N),
            skip: S_CBRANCH_SCC1,
            works_on_nonzero: true,
        },
        Test {
            name: "s_cmp_lg_u32 0, sN; s_cbranch_scc0",
            compare: sopc(S_CMP_LG_U32, ZERO, N),
            skip: S_CBRANCH_SCC0,
            works_on_nonzero: true,
        },
    ]
}

/// The lane masks sN holds before the block that writes the number.
fn old_masks() -> [(&'static str, Vec<u32>); 2] {
    [
        ("a copy of EXEC", vec![s_mov_b32(N, EXEC_LO)]),
        ("a v_cmp result", v_cmp_v0(V_CMP_GT_U32, N, 2).to_vec()),
    ]
}

fn number_or_mask(old: &[u32], source: Source, test: Test) -> Vec<u32> {
    joined(old, &source.write(), &[test.compare], test.skip, &[])
}

/// How many lanes run the block that writes the number: the whole wave, half of it, one lane.
const IN_BLOCK: [u32; 3] = [LANES, 16, 1];

fn check_numbers(source: Source, test: Test, numbers: &[u32]) {
    let mut wrong = Wrong::default();
    for (old_name, old) in old_masks() {
        let what = format!("{} over {old_name}, {}", source.name(), test.name);
        let translated = translate(&what, &number_or_mask(&old, source, test));
        for &number in numbers {
            for in_block in IN_BLOCK {
                let inputs = Inputs {
                    in_block,
                    number,
                    limits: [8, 0],
                    loaded: number,
                };
                let expected = if (number != 0) == test.works_on_nonzero {
                    ALL
                } else {
                    NONE
                };
                let what = format!("{what}, number {number:#x} written by {in_block} of 32 lanes");
                wrong.check(&what, &translated, inputs, expected);
            }
        }
    }
    wrong.none();
}

#[test]
fn number_one_lets_every_lane_work() {
    check_numbers(Source::Bfe, eq_scc1(), &[1]);
}

#[test]
fn number_zero_lets_no_lane_work() {
    check_numbers(Source::Bfe, eq_scc1(), &[0]);
}

#[test]
fn a_number_is_not_read_bit_by_bit() {
    check_numbers(Source::Bfe, eq_scc1(), &[32, 6, 128]);
}

#[test]
fn compare_not_equal_skips_on_scc0() {
    check_numbers(Source::Bfe, lg_tests()[0], &[1, 32, 0]);
}

#[test]
fn compare_not_equal_skips_on_scc1() {
    check_numbers(Source::Bfe, lg_tests()[1], &[1, 32, 0]);
}

#[test]
fn zero_as_the_first_operand_of_equal() {
    check_numbers(Source::Bfe, zero_first_tests()[0], &[1, 32, 0]);
}

#[test]
fn zero_as_the_first_operand_of_not_equal() {
    check_numbers(Source::Bfe, zero_first_tests()[1], &[1, 32, 0]);
}

#[test]
fn a_number_loaded_from_a_buffer() {
    check_numbers(Source::BufferLoad, eq_scc1(), &[1, 32, 0x8000_0000, 0]);
}

/// Programs whose sN is a lane mask on every path, with the lanes set in it when `in_block`
/// lanes run the block (0 or 32) and the masks' limits are 8 and 20.
#[allow(clippy::type_complexity)]
fn mask_programs() -> Vec<(&'static str, Vec<u32>, Vec<u32>, Vec<u32>, fn(u32) -> u32)> {
    const BELOW_8: u32 = 0xFF;
    const FROM_20: u32 = 0xFFF0_0000;
    let below = v_cmp_v0(V_CMP_GT_U32, N, 2).to_vec();
    let from = v_cmp_v0(V_CMP_LE_U32, N, 3).to_vec();
    let both = |a: &[u32], b: &[u32]| [a, b].concat();
    vec![
        (
            "a v_cmp result joined with a v_cmp result",
            below.clone(),
            from.clone(),
            vec![],
            |in_block| if in_block == 0 { BELOW_8 } else { FROM_20 },
        ),
        (
            "a copy of EXEC joined with a v_cmp result",
            vec![s_mov_b32(N, EXEC_LO)],
            from.clone(),
            vec![],
            |in_block| if in_block == 0 { ALL } else { FROM_20 },
        ),
        (
            "a v_cmp result joined with an s_and_b32 of masks",
            both(&below, &v_cmp_v0(V_CMP_LE_U32, 22, 3)),
            vec![s_mov_b32(23, EXEC_LO), s_and_b32(N, 22, 23)],
            vec![],
            |in_block| if in_block == 0 { BELOW_8 } else { FROM_20 },
        ),
        (
            "an s_and_b32 of masks",
            v_cmp_v0(V_CMP_GT_U32, 22, 2).to_vec(),
            vec![s_mov_b32(23, ZERO)],
            vec![s_mov_b32(24, EXEC_LO), s_and_b32(N, 22, 24)],
            |_| BELOW_8,
        ),
        (
            "a copy of EXEC",
            vec![],
            vec![s_mov_b32(23, ZERO)],
            vec![s_mov_b32(N, EXEC_LO)],
            |_| ALL,
        ),
    ]
}

fn mask_tests() -> Vec<Test> {
    [eq_scc1(), lg_tests()[0]]
        .into_iter()
        .chain(zero_first_tests())
        .collect()
}

fn check_masks(narrow: &[u32]) {
    let mut wrong = Wrong::default();
    for (name, before, inside, after, mask) in mask_programs() {
        for test in mask_tests() {
            let what = format!("{name}, {}", test.name);
            let compare = [&after[..], &[test.compare]].concat();
            let translated = translate(
                &what,
                &joined(&before, &inside, &compare, test.skip, narrow),
            );
            for in_block in [0, LANES] {
                let inputs = Inputs {
                    in_block,
                    limits: [8, 20],
                    ..Inputs::default()
                };
                let what = format!("{what}, {in_block} of 32 lanes in the block");
                wrong.check(&what, &translated, inputs, mask(in_block));
            }
            let empty = Inputs {
                in_block: LANES,
                limits: [0, 32],
                ..Inputs::default()
            };
            let expected = if name == "a copy of EXEC" { ALL } else { NONE };
            wrong.check(
                &format!("{what}, empty masks"),
                &translated,
                empty,
                expected,
            );
        }
    }
    wrong.none();
}

#[test]
fn a_lane_mask_on_every_path_goes_by_each_lanes_bit() {
    check_masks(&[]);
}

#[test]
fn work_under_the_compared_mask_goes_by_each_lanes_bit() {
    check_masks(&[s_mov_b32(EXEC_LO, N)]);
}

fn plain_programs(test: Test) -> [(&'static str, Vec<u32>); 3] {
    let number = Source::Bfe.write();
    let loaded = Source::BufferLoad.write();
    [
        (
            "a number joined with a number",
            joined(&number, &loaded, &[test.compare], test.skip, &[]),
        ),
        (
            "a number written before the block",
            joined(
                &number,
                &[s_mov_b32(23, ZERO)],
                &[test.compare],
                test.skip,
                &[],
            ),
        ),
        (
            "a number written after the join",
            joined(
                &[],
                &[s_mov_b32(23, ZERO)],
                &[loaded[0], loaded[1], test.compare],
                test.skip,
                &[],
            ),
        ),
    ]
}

#[test]
fn a_plain_number_on_every_path_is_one_decision_for_the_wave() {
    let mut wrong = Wrong::default();
    for test in all_tests() {
        for (name, words) in plain_programs(test) {
            let what = format!("{name}, {}", test.name);
            let translated = translate(&what, &words);
            for number in [0, 1, 32] {
                for in_block in [0, 1, 16, LANES] {
                    let inputs = Inputs {
                        in_block,
                        number,
                        loaded: number,
                        ..Inputs::default()
                    };
                    let expected = if (number != 0) == test.works_on_nonzero {
                        ALL
                    } else {
                        NONE
                    };
                    let what =
                        format!("{what}, number {number}, {in_block} of 32 lanes in the block");
                    wrong.check(&what, &translated, inputs, expected);
                }
            }
        }
    }
    wrong.none();
}

fn all_tests() -> Vec<Test> {
    [eq_scc1()]
        .into_iter()
        .chain(lg_tests())
        .chain(zero_first_tests())
        .collect()
}

#[test]
fn every_program_translates_the_same_twice() {
    let mut programs = Vec::new();
    for test in all_tests() {
        for (old_name, old) in old_masks() {
            for source in [Source::Bfe, Source::BufferLoad] {
                programs.push((
                    format!("{} over {old_name}, {}", source.name(), test.name),
                    number_or_mask(&old, source, test),
                ));
            }
        }
        for (name, before, inside, after, _) in mask_programs() {
            let compare = [&after[..], &[test.compare]].concat();
            programs.push((
                format!("{name}, {}", test.name),
                joined(&before, &inside, &compare, test.skip, &[]),
            ));
        }
        for (name, words) in plain_programs(test) {
            programs.push((format!("{name}, {}", test.name), words));
        }
    }
    for (what, words) in programs {
        assert!(
            translate(&what, &words).dxil == translate(&what, &words).dxil,
            "{what}: two translations differ"
        );
    }
}
