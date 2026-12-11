use std::fs;
use std::path::PathBuf;
use std::process::Command;

use larp_shader::emit;

fn find_dxv() -> Option<PathBuf> {
    if let Some(tools) = std::env::var_os("LARP_TOOLS") {
        let p = PathBuf::from(tools).join("dxc/bin/dxv");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn validate_with_dxv(dxil_bytes: &[u8], ctx: &str) {
    let dxv = match find_dxv() {
        Some(p) => p,
        None if std::env::var_os("LARP_ORACLE_DIR").is_some() => {
            panic!("{ctx}: LARP_ORACLE_DIR is set but LARP_TOOLS/dxc/bin/dxv was not found")
        }
        None => return,
    };
    let tmp = std::env::temp_dir().join(format!(
        "larp-w4fm-dxv-{}-{}.dxil",
        std::process::id(),
        &blake3::hash(dxil_bytes).to_hex()[..12]
    ));
    fs::write(&tmp, dxil_bytes).unwrap();
    let out = Command::new(dxv).arg(&tmp).output().unwrap();
    let _ = fs::remove_file(&tmp);
    assert!(
        out.status.success(),
        "{ctx}: dxv failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn w4_fast_math_default_off_graphics_dxv_and_cs_untouched() {
    assert!(!emit::fast_math_enabled());
    emit::set_host_max_wave(32);
    emit::set_view_heap_limit(999999);
    emit::set_view_title_limit(606782);

    let embedded: &[(&str, &[u8], bool)] = &[
        ("ms-fp16-pack2", include_bytes!("mesh-fp16-io/ms-fp16-pack2.bin"), true),
        ("ps-fp16-pack2", include_bytes!("mesh-fp16-io/ps-fp16-pack2.bin"), true),
        ("vs-fp16-pack2", include_bytes!("mesh-fp16-io/vs-fp16-pack2.bin"), true),
        ("dead_lds_cs", include_bytes!("rayquery-dead-lds/dead_lds_cs.bin"), false),
        ("sparse_lds_cs", include_bytes!("rayquery-dead-lds/sparse_lds_cs.bin"), false),
    ];

    for &(name, guest, is_graphics) in embedded {
        let def = emit::translate(guest).unwrap();
        let off = emit::with_fast_math(false, || emit::translate(guest)).unwrap();
        assert_eq!(def.dxil, off.dxil, "{name}: default vs explicit off");
        let on = emit::with_fast_math(true, || emit::translate(guest)).unwrap();
        validate_with_dxv(&on.dxil, name);
        let off_k = emit::with_fast_math(false, || emit::rules_for(guest));
        let on_k = emit::with_fast_math(true, || emit::rules_for(guest));
        if is_graphics {
            assert_ne!(off_k, on_k, "{name}: graphics rules_for must include 8/9 tag");
        } else {
            assert_eq!(off_k, on_k, "{name}: compute rules_for must remain untouched");
            assert_eq!(def.dxil, on.dxil, "{name}: compute DXIL must stay byte-identical");
        }
    }

    if let Some(root) = std::env::var_os("LARP_ORACLE_DIR").map(PathBuf::from) {
        let mut validated = 0usize;
        for sub in ["shaders", "mesh-shaders"] {
            if let Ok(entries) = fs::read_dir(root.join(sub)) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path
                        .extension()
                        .and_then(|s| s.to_str())
                        .is_some_and(|x| x == "bin" || x == "dxbc")
                    {
                        continue;
                    }
                    let guest = fs::read(&path).unwrap();
                    let Ok(def) = emit::translate(&guest) else { continue };
                    let off = emit::with_fast_math(false, || emit::translate(&guest)).unwrap();
                    assert_eq!(def.dxil, off.dxil, "{}: default vs explicit off", path.display());
                    let on = emit::with_fast_math(true, || emit::translate(&guest)).unwrap();
                    validate_with_dxv(&on.dxil, &path.display().to_string());
                    validated += 1;
                }
            }
        }
        assert!(validated >= 24, "expected >= 24 oracle shaders validated, got {validated}");
    }
}
