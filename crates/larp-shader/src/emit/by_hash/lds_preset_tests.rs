use super::super::lower::{self, Parts, cube_least_level_tests::dxil_records};
use super::*;
use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
use crate::{io, ir, resource, structure};

const TRACED_LIGHTS: u64 = 0x559d_9f01_84e1_5fe3;
const OTHERS: [u64; 4] = [0, TRACED_LIGHTS ^ 1, 0x07c9_3bfb_77fe_cebb, 0x4e81_6e1e_f600_ddcf];
const FAR: u32 = 0x7C00_7C00;
const CONSOLE_BYTES: u32 = 2560;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Event {
    /// The dword and the value, where they are constants.
    Store(Option<u32>, Option<u32>),
    Load,
    Atomic,
    Barrier,
}

/// The program's own store of a constant to a fixed dword.
const OWN_STORE: Event = Event::Store(Some(3), Some(33));

/// Each thread reads a dword of its own, writes it, stores [`OWN_STORE`], meets the group and
/// reads another's dword.
fn program(lds_bytes: u32) -> NativeProgram {
    let mut words: Vec<u32> = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5]
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0
    ];
    if lds_bytes > 0 {
        words.extend([
            0xD8D8_0000,
            0x0300_0001, // ds_read_b32 v3, v1
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0xD834_0000,
            0x0000_0001, // ds_write_b32 v1, v0
            0x7E0A_028C, // v_mov_b32 v5, 12
            0x7E0C_02A1, // v_mov_b32 v6, 33
            0xD834_0000,
            0x0000_0605, // ds_write_b32 v5, v6
            0xBF8A_0000, // s_barrier
            0xD8D8_0004,
            0x0000_0001, // ds_read_b32 v0, v1 offset:4
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0xE070_0004,
            0x8002_0300, // buffer_store_dword v3, off, s[8:11], 0 offset:4
        ]);
    }
    words.extend([
        0xE070_0000,
        0x8002_0000, // buffer_store_dword v0, off, s[8:11], 0
        0xBF81_0000, // s_endpgm
    ]);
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
        vgprs: 8,
        layout: vec![param(RootType::Constants, 4, 0, 0), param(RootType::Table, 1, 4, 1)],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1 | lds_bytes.div_ceil(512) << 15, threads: [64, 1, 1] }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

fn dxil(lds_bytes: u32, lowering: Lowering, host_wave: u32) -> Vec<u8> {
    let native = program(lds_bytes);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &native).expect("io::raise");
    let _lowering = enter_lowering(lowering);
    let wave32 = lower::TEST_HOST_WAVE32.replace(Some(host_wave == 32));
    let wave = lower::TEST_HOST_WAVE.replace(Some(host_wave));
    let lowered = lower::lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    });
    lower::TEST_HOST_WAVE.set(wave);
    lower::TEST_HOST_WAVE32.set(wave32);
    lowered.expect("lower").dxil
}

/// What the emitted function does to group memory, and its group barriers, in the order of
/// its text.
fn events(dxil: &[u8]) -> Vec<Event> {
    #[derive(Clone, Copy)]
    enum Value {
        Constant(u32),
        Memory(Option<u32>),
        Barrier,
        Other,
    }
    let mut returns = Vec::<Option<u64>>::new();
    let mut void = None;
    let mut values = Vec::<Value>::new();
    let mut events = Vec::new();
    dxil_records(dxil, |block, code, ops| {
        let value = |back: u64| values[values.len() - back as usize];
        let constant = |v| if let Value::Constant(x) = v { Some(x) } else { None };
        let made = match (block, code) {
            (Some(17), 1 | 19) => return,
            (Some(17), _) => {
                if code == 2 {
                    void = Some(returns.len() as u64);
                }
                returns.push((code == 21).then(|| ops[1]));
                return;
            }
            (Some(8), 7 | 8) => Value::Other,
            (Some(11), 1) => return,
            (Some(11), 4) => {
                let x = (ops[0] >> 1) as u32;
                Value::Constant(if ops[0] & 1 == 0 { x } else { x.wrapping_neg() })
            }
            (Some(11), 2) => Value::Constant(0),
            (Some(11), _) => Value::Other,
            (Some(14), 1) => {
                let name: String = ops[1..].iter().map(|&c| char::from(c as u8)).collect();
                match name.as_str() {
                    "lds" => values[ops[0] as usize] = Value::Memory(None),
                    "dx.op.barrier" => values[ops[0] as usize] = Value::Barrier,
                    _ => {}
                }
                return;
            }
            (Some(12), 1 | 10 | 11) => return,
            (Some(12), 43) => match value(ops[2]) {
                Value::Memory(_) => Value::Memory(constant(value(ops[4]))),
                _ => Value::Other,
            },
            (Some(12), 44) => {
                if let Value::Memory(dword) = value(ops[0]) {
                    events.push(Event::Store(dword, constant(value(ops[1]))));
                }
                return;
            }
            (Some(12), 20 | 38 | 46) => {
                if let Value::Memory(_) = value(ops[0]) {
                    events.push(if code == 20 { Event::Load } else { Event::Atomic });
                }
                Value::Other
            }
            (Some(12), 34) => {
                if let Value::Barrier = value(ops[3]) {
                    events.push(Event::Barrier);
                }
                if returns[ops[2] as usize] == void {
                    return;
                }
                Value::Other
            }
            (Some(12), 2 | 3 | 6 | 16 | 26 | 28 | 29) => Value::Other,
            (Some(12), _) => panic!("an instruction record {code} this reader does not know"),
            _ => return,
        };
        values.push(made);
    });
    events
}

fn is_fill(e: &Event) -> bool {
    matches!(e, Event::Store(_, Some(FAR)))
}

/// The events, once the reader is seen to find the program's own.
fn events_of(lds_bytes: u32, lowering: Lowering, host_wave: u32) -> Vec<Event> {
    let events = events(&dxil(lds_bytes, lowering, host_wave));
    if lds_bytes > 0 {
        for (what, seen) in [
            ("store", events.contains(&Event::Store(None, None))),
            ("store of a constant", events.contains(&OWN_STORE)),
            ("load", events.contains(&Event::Load)),
            ("barrier", events.contains(&Event::Barrier)),
        ] {
            assert!(seen, "the program's own {what} is not in {events:?}");
        }
    }
    events
}

#[test]
fn the_traced_lights_start_with_four_dwords_of_infinity() {
    for host_wave in [32, 64] {
        let events = events_of(CONSOLE_BYTES, lowering_of(TRACED_LIGHTS), host_wave);
        let mut filled: Vec<_> = events
            .iter()
            .filter_map(|e| match *e {
                Event::Store(dword, Some(FAR)) => Some(dword),
                _ => None,
            })
            .collect();
        filled.sort();
        assert_eq!(
            filled,
            [Some(509), Some(510), Some(511), Some(512)],
            "559d9f01, waves of {host_wave}: the dwords set to {FAR:#x}, against those the rule names"
        );
    }
}

#[test]
fn the_infinities_come_before_the_program_touches_group_memory_or_meets() {
    for host_wave in [32, 64] {
        let events = events_of(CONSOLE_BYTES, lowering_of(TRACED_LIGHTS), host_wave);
        let last = events
            .iter()
            .rposition(is_fill)
            .unwrap_or_else(|| panic!("559d9f01, waves of {host_wave}: no rule fills its group memory: {events:?}"));
        let own = |e: &Event| match e {
            Event::Load | Event::Barrier => true,
            Event::Store(..) => !is_fill(e),
            Event::Atomic => false,
        };
        let first = events.iter().position(own).expect("the program's own accesses");
        assert!(last < first, "waves of {host_wave}: {events:?}");
    }
}

#[test]
fn other_programs_get_no_infinities() {
    for host_wave in [32, 64] {
        let plain = dxil(CONSOLE_BYTES, Lowering::default(), host_wave);
        for h in OTHERS {
            let lowering = lowering_of(h);
            assert!(lowering.lds_preset.is_empty(), "{h:016x}");
            let events = events_of(CONSOLE_BYTES, lowering, host_wave);
            assert!(!events.iter().any(is_fill), "{h:016x}, waves of {host_wave}: {events:?}");
            assert!(dxil(CONSOLE_BYTES, lowering, host_wave) == plain, "{h:016x}, waves of {host_wave}: other DXIL");
        }
    }
    assert!(LDS_PRESET.iter().all(|e| e.0 == TRACED_LIGHTS), "a program besides 559d9f01 is filled");
}

#[test]
fn a_smaller_group_memory_gets_no_store_past_its_end() {
    for host_wave in [32, 64] {
        for bytes in [0, 512, 2048] {
            let events = events_of(bytes, lowering_of(TRACED_LIGHTS), host_wave);
            for e in &events {
                if let Event::Store(Some(dword), _) = *e {
                    assert!(4 * dword < bytes, "{bytes} bytes, waves of {host_wave}: {events:?}");
                }
            }
        }
    }
}
