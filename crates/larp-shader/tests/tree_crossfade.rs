use std::path::PathBuf;

use larp_shader::emit::sites::sun_shadows::tree_crossfade::with_switch;
use larp_shader::{Container, NativeProgram, emit, native_programs};

const TREE_CULLS: [&str; 6] = [
    "21f7ad7863620328",
    "55679a0547649d0b",
    "6b638f32efd6f858",
    "7c9a6a83826cdfac",
    "89d08e561897d4e5",
    "da96a8117d87567a",
];

const S_CODE_END: [u8; 4] = 0xbf9f_0000u32.to_le_bytes();
const WAIT_FOR_SCALAR_LOADS: [u8; 4] = 0xbf8c_c07fu32.to_le_bytes();

fn stored(container: &[u8]) -> NativeProgram {
    let parsed = Container::parse(container).unwrap();
    parsed.parts.iter().filter_map(|part| native_programs(part.data).ok()).flatten().next().unwrap()
}

#[test]
fn the_tree_culls_take_the_longer_change_and_reach_their_views_as_before() {
    let Some(dir) = std::env::var_os("LARP_CORPUS_DXBC_DIR").map(PathBuf::from) else {
        eprintln!(
            "NOTICE: skipping the_tree_culls_take_the_longer_change_and_reach_their_views_as_before \
             (no corpus; set LARP_CORPUS_DXBC_DIR to enforce)"
        );
        return;
    };
    emit::set_host_nvidia(true);
    emit::set_host_nvidia_windows(true);
    emit::set_host_max_wave(32);
    emit::set_host_native_16bit(true);

    for hash in TREE_CULLS {
        let container = std::fs::read(dir.join(format!("{hash}.dxbc"))).unwrap();
        let program = stored(&container);
        let made = |value: &str| {
            with_switch(value, || (larp_shader::spill::patched_code(&program), emit::rules_for(&container), emit::translate(&container).unwrap()))
        };
        let (title, twice, four) = (made("1"), made("2"), made("4"));
        assert_eq!(title.0, program.code, "{hash}");
        for longer in [&twice, &four] {
            let changed: Vec<usize> = (0..program.code.len()).step_by(4).filter(|&at| longer.0[at..at + 4] != program.code[at..at + 4]).collect();
            let (entry, behind) = changed.split_first().expect("a changed program");
            assert!(behind.len() >= 14 && behind.windows(2).all(|w| w[1] == w[0] + 4), "{hash} {entry:#x} {behind:x?}");
            assert!(behind.iter().all(|&at| program.code[at..at + 4] == S_CODE_END), "{hash} {behind:x?}");
            assert_eq!(program.code[*entry..entry + 4], WAIT_FOR_SCALAR_LOADS, "{hash} {entry:#x}");
            assert_eq!(longer.0[behind[0]..behind[0] + 4], WAIT_FOR_SCALAR_LOADS, "{hash} {behind:x?}");
            assert_ne!(longer.1, title.1, "{hash}");
            assert_ne!(longer.2.dxil, title.2.dxil, "{hash}");
            assert_eq!(longer.2.static_views, title.2.static_views, "{hash}");
            assert_eq!(longer.2.root_indexed_views, title.2.root_indexed_views, "{hash}");
        }
        assert_ne!(twice.1, four.1, "{hash}");
        assert_ne!(twice.2.dxil, four.2.dxil, "{hash}");
    }
}
