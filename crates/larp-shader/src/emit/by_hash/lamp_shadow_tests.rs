use super::*;
use crate::gfx10::{self, Fields, Instruction, Operand};
use std::collections::BTreeSet;

const S_ENDPGM: u32 = 0xBF81_0000;
const S_MOV_B64_EXEC_S2: u32 = 0xBEFE_0402;
const LANES: usize = 64;

struct Denoiser {
    name: &'static str,
    len: usize,
    fnv: u64,
    averaging: (usize, usize),
    early: &'static [(usize, usize)],
    /// The register the early pixels' own value comes from, where it is not v5 already.
    own_value: Option<u8>,
}

const DENOISERS: [Denoiser; 2] = [
    Denoiser {
        name: "b1eb",
        len: 9536,
        fnv: 0xb4e6_f7a4_f66f_a67a,
        averaging: (0x23c0, 0x241c),
        early: &[(0x640, 0x64c), (0x688, 0x690)],
        own_value: None,
    },
    Denoiser {
        name: "c078",
        len: 9536,
        fnv: 0xc068_29c0_7137_5be2,
        averaging: (0x2388, 0x23e4),
        early: &[(0x620, 0x62c), (0x650, 0x658), (0x668, 0x670)],
        own_value: Some(7),
    },
];

impl Denoiser {
    fn rules(&self) -> Vec<&'static Code> {
        let mut rules: Vec<_> = CODE.iter().filter(|r| r.len == self.len && r.fnv == self.fnv).collect();
        rules.sort_by_key(|r| r.from);
        rules
    }

    fn rule(&self, (from, to): (usize, usize)) -> Option<&'static Code> {
        self.rules().into_iter().find(|r| (r.from, r.to) == (from, to))
    }
}

fn averaging_rules() -> Vec<(&'static Denoiser, Vec<Instruction>)> {
    let missing: Vec<_> = DENOISERS.iter().filter(|d| d.rule(d.averaging).is_none()).map(|d| d.name).collect();
    assert!(missing.is_empty(), "no rule for the averaging of {missing:?}");
    DENOISERS.iter().map(|d| (d, stretch(d.rule(d.averaging).unwrap(), &[S_MOV_B64_EXEC_S2]))).collect()
}

/// The rule's words, `s_nop` up to its end, then `after` and `s_endpgm`.
fn stretch(rule: &Code, after: &[u32]) -> Vec<Instruction> {
    let size = (rule.to - rule.from) / 4;
    assert!(rule.words.len() <= size, "{:#x}: {} words in a stretch of {size}", rule.from, rule.words.len());
    let mut words = rule.words.to_vec();
    words.resize(size, S_NOP);
    words.extend(after);
    decoded(&words)
}

fn decoded(words: &[u32]) -> Vec<Instruction> {
    let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend(S_ENDPGM.to_le_bytes());
    gfx10::decode(&bytes).expect("the words decode")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Register {
    S(u8),
    V(u8),
}

/// One console wave of 64 lanes.
#[derive(Clone)]
struct Wave {
    s: [u32; 128],
    v: Vec<[u32; LANES]>,
    written: BTreeSet<Register>,
}

impl Wave {
    /// Every register holds a value of its own (NaNs in the VGPRs) that no program should read.
    fn new(exec: u64) -> Wave {
        let mut wave = Wave {
            s: std::array::from_fn(|i| 0xDEAD_0000 | i as u32),
            v: (0..256u32).map(|r| std::array::from_fn(|l| 0x7FC0_0000 | r << 8 | l as u32)).collect(),
            written: BTreeSet::new(),
        };
        wave.set_pair(126, exec);
        wave
    }

    fn pair(&self, code: u8) -> u64 {
        u64::from(self.s[code as usize]) | u64::from(self.s[code as usize + 1]) << 32
    }

    fn set_pair(&mut self, code: u8, x: u64) {
        self.s[code as usize] = x as u32;
        self.s[code as usize + 1] = (x >> 32) as u32;
    }

    fn exec(&self) -> u64 {
        self.pair(126)
    }

    fn float(&self, reg: u8, lane: usize) -> f32 {
        f32::from_bits(self.v[reg as usize][lane])
    }

    fn mask(&self, op: &Operand) -> u64 {
        match *op {
            Operand::Scalar { code, dwords: 2 } => self.pair(code),
            _ => panic!("a lane mask in {op:?}"),
        }
    }

    fn write_mask(&mut self, op: &Option<Operand>, x: u64) {
        let Some(Operand::Scalar { code, dwords: 2 }) = *op else { panic!("a lane mask to {op:?}") };
        self.set_pair(code, x);
        self.written.extend([Register::S(code), Register::S(code + 1)]);
    }

    fn write_scalar(&mut self, op: &Option<Operand>, x: u32) {
        let Some(Operand::Scalar { code, dwords: 1 }) = *op else { panic!("a scalar to {op:?}") };
        self.s[code as usize] = x;
        self.written.insert(Register::S(code));
    }

    fn source(&self, op: &Operand, lane: usize) -> u32 {
        const FLOATS: [f32; 8] = [0.5, -0.5, 1.0, -1.0, 2.0, -2.0, 4.0, -4.0];
        match *op {
            Operand::Scalar { code, dwords: 1 } => self.s[code as usize],
            Operand::Vector { reg, dwords: 1 } => self.v[reg as usize][lane],
            Operand::Const(code @ 128..=192) => u32::from(code) - 128,
            Operand::Const(code @ 193..=208) => (192 - i32::from(code)) as u32,
            Operand::Const(code @ 240..=247) => FLOATS[code as usize - 240].to_bits(),
            Operand::Literal(x) => x,
            _ => panic!("the wave does not know the operand {op:?}"),
        }
    }

    fn run(&mut self, code: &[Instruction]) {
        let mut pc = 0;
        for _ in 0..10_000 {
            let inst = &code[pc];
            let name = inst.name().unwrap_or("an unnamed instruction");
            let exec = self.exec();
            pc += 1;
            match (name, inst.fields(true)) {
                ("s_endpgm", _) => return,
                ("s_nop", _) => {}
                ("s_cbranch_execnz", Fields::Sopp { imm }) => {
                    if exec != 0 {
                        let target = inst.offset as i64 + 4 + 4 * i64::from(imm as i16);
                        pc = code.iter().position(|i| i.offset as i64 == target).expect("a branch inside the stretch");
                    }
                }
                ("s_mov_b64", Fields::Sop { dst, src, .. }) => self.write_mask(&dst, self.mask(&src[0])),
                ("s_andn2_wrexec_b64", Fields::Sop { dst, src, .. }) => {
                    let left = self.mask(&src[0]) & !exec;
                    self.write_mask(&dst, left);
                    self.set_pair(126, left);
                }
                (_, Fields::Valu(valu)) => {
                    assert!(
                        valu.sdwa.is_none()
                            && valu.dpp.is_none()
                            && !valu.clamp
                            && (valu.omod, valu.neg, valu.abs, valu.opsel) == (0, 0, 0, 0),
                        "the wave does not know the modifiers of {}",
                        inst.text(true)
                    );
                    self.valu(name, &valu, exec);
                }
                _ => panic!("the wave does not know {}", inst.text(true)),
            }
        }
        panic!("the stretch does not end");
    }

    fn valu(&mut self, name: &str, valu: &gfx10::Valu, exec: u64) {
        let src = &valu.src;
        match name {
            "v_readfirstlane_b32" => {
                let first = if exec == 0 { 0 } else { exec.trailing_zeros() as usize };
                return self.write_scalar(&valu.dst, self.source(&src[0], first));
            }
            "v_readlane_b32" => {
                assert!(!matches!(src[1], Operand::Vector { .. }), "a lane number in a VGPR");
                let lane = self.source(&src[1], 0) as usize % LANES;
                return self.write_scalar(&valu.dst, self.source(&src[0], lane));
            }
            "v_cmpx_eq_u32" => {
                let equal = running(exec).filter(|&l| self.source(&src[0], l) == self.source(&src[1], l));
                let left = equal.fold(0, |m, l| m | 1u64 << l);
                return self.set_pair(126, left);
            }
            _ => {}
        }
        let float = |wave: &Wave, k: usize, l: usize| f32::from_bits(wave.source(&src[k], l));
        let Some(Operand::Vector { reg, dwords: 1 }) = valu.dst else { panic!("{name} to {:?}", valu.dst) };
        for l in running(exec) {
            self.v[reg as usize][l] = match name {
                "v_mov_b32" => self.source(&src[0], l),
                "v_add_nc_u32" => self.source(&src[0], l).wrapping_add(self.source(&src[1], l)),
                "v_add_f32" => (float(self, 0, l) + float(self, 1, l)).to_bits(),
                "v_mul_f32" => (float(self, 0, l) * float(self, 1, l)).to_bits(),
                _ => panic!("the wave does not know {name}"),
            };
        }
        self.written.insert(Register::V(reg));
    }
}

fn running(exec: u64) -> impl Iterator<Item = usize> {
    (0..LANES).filter(move |l| exec >> l & 1 != 0)
}

const RUNNING: [u64; 9] = [
    u64::MAX,
    0x0000_0000_FFFF_FFFF,
    0xFFFF_FFFF_0000_0000,
    0x5555_5555_5555_5555,
    0x8000_0010_0400_0021,
    0x7FFF_FFFE_FFFF_FFFE,
    1,
    1 << 63,
    0,
];

/// Each lane's neighbours 8 and 9.
const NEIGHBOURS: [(&str, fn(usize) -> (usize, usize)); 7] = [
    ("right and below", |l| ((l + 1) % LANES, (l + 8) % LANES)),
    ("left and above", |l| (l.saturating_sub(1), l.saturating_sub(8))),
    ("itself and its mirror", |l| (l, LANES - 1 - l)),
    ("pairs", |l| (l ^ 1, l ^ 8)),
    ("one lane for all", |_| (17, 17)),
    ("the two ends", |_| (0, 63)),
    ("scattered", |l| ((l * 37 + 11) % LANES, (l * 23 + 5) % LANES)),
];

fn own_values(l: usize) -> f32 {
    ((l * 29 + 7) % LANES) as f32 / 63.0
}

fn sums(l: usize) -> f32 {
    ((l * 13 + 5) % LANES) as f32 / 9.0
}

/// The state the averaging starts from: a lane that does not run holds only its own value.
fn before_averaging(
    exec: u64,
    neighbours: fn(usize) -> (usize, usize),
    own: impl Fn(usize) -> f32,
    sum: impl Fn(usize) -> f32,
) -> Wave {
    let mut wave = Wave::new(exec);
    for l in 0..LANES {
        wave.v[5][l] = own(l).to_bits();
    }
    for l in running(exec) {
        let (eighth, ninth) = neighbours(l);
        let part = l % (ninth + 1);
        wave.v[0][l] = eighth as u32;
        wave.v[8][l] = (ninth - part) as u32;
        wave.v[9][l] = part as u32;
        wave.v[10][l] = sum(l).to_bits();
    }
    wave
}

fn each_mix(mut check: impl FnMut(&str, u64, fn(usize) -> (usize, usize))) {
    for exec in RUNNING {
        for (name, neighbours) in NEIGHBOURS {
            check(name, exec, neighbours);
        }
    }
}

#[test]
fn the_wave_of_these_tests_reads_other_lanes_one_by_one() {
    let code = decoded(&[
        0xBE8A_047E, // s_mov_b64 s[10:11], exec
        0xBE8C_047E, // s_mov_b64 s[12:13], exec
        0x7E1C_0514, // v_readfirstlane_b32 s14, v20
        0x7DA4_280E, // v_cmpx_eq_u32 s14, v20
        0xD760_000F,
        0x0000_1D15, // v_readlane_b32 s15, v21, s14
        0x7E2C_020F, // v_mov_b32 v22, s15
        0xBE8C_3A0C, // s_andn2_wrexec_b64 s[12:13], s[12:13]
        0xBF89_FFF9, // s_cbranch_execnz to the v_readfirstlane_b32
        0xBEFE_040A, // s_mov_b64 exec, s[10:11]
    ]);
    assert_eq!(code.len(), 10);
    each_mix(|name, exec, neighbours| {
        let mut wave = Wave::new(exec);
        for l in 0..LANES {
            wave.v[20][l] = neighbours(l).0 as u32;
            wave.v[21][l] = 1000 + l as u32;
        }
        let before = wave.clone();
        wave.run(&code);
        for l in 0..LANES {
            let runs = exec >> l & 1 != 0;
            let want = if runs { 1000 + neighbours(l).0 as u32 } else { before.v[22][l] };
            assert_eq!(wave.v[22][l], want, "{name}, exec {exec:#x}, lane {l}");
        }
        assert_eq!(wave.exec(), exec);
    });
}

#[test]
fn the_averaging_gives_a_ninth_of_the_nine_values() {
    for (denoiser, code) in averaging_rules() {
        each_mix(|name, exec, neighbours| {
            let mut wave = before_averaging(exec, neighbours, own_values, sums);
            wave.run(&code);
            for l in running(exec) {
                let (eighth, ninth) = neighbours(l);
                let sum = f64::from(sums(l)) + f64::from(own_values(eighth)) + f64::from(own_values(ninth));
                let got = f64::from(wave.float(5, l));
                assert!(
                    (got - sum / 9.0).abs() <= 1e-6,
                    "{}: {name}, exec {exec:#x}, lane {l}: {got}, not {}",
                    denoiser.name,
                    sum / 9.0
                );
            }
        });
    }
}

#[test]
fn nine_equal_values_average_to_that_value_and_the_average_stays_in_range() {
    for (denoiser, code) in averaging_rules() {
        each_mix(|name, exec, neighbours| {
            for x in [0.0f32, 1e-3, 0.25, 1.0 / 3.0, 0.7, 0.999, 1.0] {
                let sum = (0..7).fold(0.0, |s, _| s + x);
                let mut wave = before_averaging(exec, neighbours, |_| x, |_| sum);
                wave.run(&code);
                for l in running(exec) {
                    let got = wave.float(5, l);
                    let at = format!("{}: {name}, exec {exec:#x}, lane {l}: {got} for {x}", denoiser.name);
                    assert!((got - x).abs() <= 1e-6, "{at}");
                    assert!((0.0..=1.0).contains(&got), "{at}");
                }
            }
        });
    }
}

#[test]
fn the_averaging_reads_no_lanes_new_value() {
    for (denoiser, code) in averaging_rules() {
        each_mix(|name, exec, neighbours| {
            // Before the stretch v5 is 1 everywhere; after it 2/9, so a new value read shows.
            let mut wave = before_averaging(exec, neighbours, |_| 1.0, |_| 0.0);
            wave.run(&code);
            for l in running(exec) {
                let got = wave.float(5, l);
                assert!(
                    (got - 2.0 / 9.0).abs() <= 1e-6,
                    "{}: {name}, exec {exec:#x}, lane {l} read a new value: {got}",
                    denoiser.name
                );
            }
        });
    }
}

#[test]
fn the_averaging_leaves_the_lanes_and_registers_the_program_goes_on_with() {
    const AFTER: u64 = 0xF0F0_1234_8765_0F0F;
    for (denoiser, code) in averaging_rules() {
        each_mix(|name, exec, neighbours| {
            let at = format!("{}: {name}, exec {exec:#x}", denoiser.name);
            let mut before = before_averaging(exec, neighbours, own_values, sums);
            before.set_pair(2, AFTER);
            let mut wave = before.clone();
            wave.run(&code);
            assert_eq!(wave.pair(2), AFTER, "{at}: s[2:3]");
            assert_eq!(wave.exec(), AFTER, "{at}: EXEC past the stretch");
            for reg in [2, 4, 6] {
                assert_eq!(wave.v[reg], before.v[reg], "{at}: v{reg}");
            }
            for l in (0..LANES).filter(|l| exec >> l & 1 == 0) {
                assert_eq!(wave.v[5][l], before.v[5][l], "{at}: v5 of lane {l}, which does not run");
            }
        });
    }
}

#[test]
fn early_pixels_keep_their_own_value_and_write_nothing_else() {
    let missing: Vec<_> = DENOISERS
        .iter()
        .flat_map(|d| d.early.iter().filter(|&&at| d.rule(at).is_none()).map(|at| format!("{} {:#x}", d.name, at.0)))
        .collect();
    assert!(missing.is_empty(), "no rule for the early pixels at {missing:?}");
    for denoiser in &DENOISERS {
        for exec in RUNNING {
            let at = format!("{}, exec {exec:#x}", denoiser.name);
            let mut before = Wave::new(exec);
            for l in 0..LANES {
                before.v[denoiser.own_value.unwrap_or(5) as usize][l] = own_values(l).to_bits();
            }
            let mut wave = before.clone();
            for &early in denoiser.early {
                wave.run(&stretch(denoiser.rule(early).unwrap(), &[]));
            }
            for l in running(exec) {
                assert_eq!(wave.float(5, l), own_values(l), "{at}, lane {l}: v5");
            }
            let may_write: BTreeSet<_> = denoiser.own_value.map(|_| Register::V(5)).into_iter().collect();
            assert!(wave.written.is_subset(&may_write), "{at}: writes {:?}", wave.written);
            assert_eq!(wave.exec(), exec, "{at}: EXEC");
        }
    }
}

#[test]
fn the_denoisers_have_their_stretches_replaced_on_every_host() {
    for denoiser in &DENOISERS {
        let rules = denoiser.rules();
        let mut want = denoiser.early.to_vec();
        want.push(denoiser.averaging);
        let found: Vec<_> = rules.iter().map(|r| (r.from, r.to)).collect();
        assert_eq!(found, want, "{}: the stretches with a rule, against those it needs", denoiser.name);
        for r in &rules {
            let at = format!("{} {:#x}", denoiser.name, r.from);
            assert!(r.every_host, "{at}: the fault is the game's, not a host's");
            assert!(r.from < r.to && r.to <= r.len, "{at}: outside the program");
            assert_eq!((r.from | r.to) & 3, 0, "{at}: not on whole words");
            assert!(4 * r.words.len() <= r.to - r.from, "{at}: words past the stretch");
        }
        assert!(rules.windows(2).all(|w| w[0].to <= w[1].from), "{}: stretches overlap", denoiser.name);
    }
}

#[test]
fn other_code_of_the_denoisers_length_is_left_alone() {
    for fill in [S_NOP, S_ENDPGM, 0x7E0A_0305] {
        let title: Vec<u8> = std::iter::repeat_n(fill.to_le_bytes(), 9536 / 4).flatten().collect();
        assert!(DENOISERS.iter().all(|d| d.len == title.len() && d.fnv != code_key(&title)));
        let mut code = title.clone();
        replace_code(&mut code);
        assert!(code == title, "{fill:#010x}");
    }
}

#[test]
fn the_traced_light_masks_run_as_whole_waves() {
    for h in [0x07c9_3bfb_77fe_cebb, 0x4e81_6e1e_f600_ddcf] {
        assert_eq!(WHOLE.iter().filter(|e| e.0 == h).count(), 1, "{h:016x}: entries in whole.rs");
        assert_eq!(rule_of(h), Some(Rule::WaveWide), "{h:016x}");
    }
}
