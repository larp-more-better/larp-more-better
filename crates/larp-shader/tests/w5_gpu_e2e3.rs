//! Parity, DXIL/DXV validity, and firing tests for `W5-E2-LDS-PRELOAD`, `W5-E3-STRIPPED-GONE`, and `W5-WAVE-ID-FAST`.

use larp_shader::{Container, DxilProgram, FourCC, ShaderKind, emit};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn assert_valid_dxil_container(dxil_bytes: &[u8], expected_kind: Option<ShaderKind>, ctx: &str) {
    let container = Container::parse(dxil_bytes).unwrap_or_else(|e| panic!("{ctx}: {e}"));
    let part = container.part(FourCC::DXIL).unwrap_or_else(|| panic!("{ctx}: missing DXIL part"));
    let prog = DxilProgram::parse(part.data).unwrap_or_else(|e| panic!("{ctx}: {e}"));
    if let Some(kind) = expected_kind {
        assert_eq!(prog.kind, kind, "{ctx}: unexpected shader kind");
    }
    assert!(prog.is_standard_layout(), "{ctx}: non-standard DXIL layout");
    assert!(prog.bitcode.len() > 4, "{ctx}: empty bitcode");
    assert!(dxil_bytes.len() >= 20 && dxil_bytes[4..20].iter().any(|&b| b != 0), "{ctx}: zero digest");
}

#[test]
fn w5_e2_and_wave_id_fast_default_off_and_translate_oracles() {
    assert!(!emit::w5_e2_lds_preload_enabled());
    assert!(!emit::w5_wave_id_fast_enabled());

    let Some(root) = std::env::var_os("LARP_ORACLE_DIR").map(std::path::PathBuf::from) else { return };
    emit::set_host_max_wave(32);
    emit::set_view_heap_limit(999999);
    emit::set_view_title_limit(606782);

    let shaders_dir = root.join("shaders");
    for stem in ["wave64_sum", "lds_barrier", "inline_rayquery", "native_fp16", "desc_waterfall"] {
        let guest = fs::read(shaders_dir.join(format!("{stem}.bin"))).unwrap();
        let Ok(def) = emit::translate(&guest) else {
            assert_eq!(stem, "inline_rayquery", "unexpected failure for {stem}");
            continue;
        };
        let explicit_off = emit::with_w5_e2_lds_preload(false, || {
            emit::with_w5_wave_id_fast(false, || emit::translate(&guest))
        }).unwrap();
        assert_eq!(def.dxil, explicit_off.dxil, "{stem}: default vs explicit off");

        let only_e2 = emit::with_w5_e2_lds_preload(true, || emit::translate(&guest)).unwrap();
        let only_wave = emit::with_w5_wave_id_fast(true, || emit::translate(&guest)).unwrap();
        assert_valid_dxil_container(&only_e2.dxil, Some(ShaderKind::Compute), stem);
        assert_valid_dxil_container(&only_wave.dxil, Some(ShaderKind::Compute), stem);
        if matches!(stem, "wave64_sum" | "lds_barrier") {
            assert_ne!(def.dxil, only_wave.dxil, "{stem}: Wave64 CS should eliminate LDS atomic");
        }
    }

    if let Ok(entries) = fs::read_dir(root.join("mesh-shaders")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("dxbc") { continue; }
            let guest = fs::read(&path).unwrap();
            let def = emit::translate(&guest).unwrap();
            let e2_wave = emit::with_w5_e2_lds_preload(true, || {
                emit::with_w5_wave_id_fast(true, || emit::translate(&guest))
            }).unwrap();
            assert_valid_dxil_container(&e2_wave.dxil, Some(ShaderKind::Mesh), &path.display().to_string());
            assert_eq!(def.dxil, e2_wave.dxil, "{}: mesh shader must stay identical", path.display());
        }
    }

}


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
    assert_valid_dxil_container(dxil_bytes, None, ctx);
    let Some(dxv) = find_dxv() else { return };
    let tmp = std::env::temp_dir().join(format!(
        "larp-e3-dxv-{}-{}.dxil",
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
fn w5_e3_stripped_gone_default_off_dxv_and_hot_oracles() {
    assert!(!emit::w5_e3_stripped_gone_enabled());

    if let Some(root) = std::env::var_os("LARP_ORACLE_DIR").map(PathBuf::from) {
        emit::set_host_max_wave(32);
        emit::set_view_heap_limit(999999);
        emit::set_view_title_limit(606782);

        for sub in ["shaders", "mesh-shaders"] {
            if let Ok(entries) = fs::read_dir(root.join(sub)) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.extension().and_then(|s| s.to_str()).is_some_and(|x| x == "bin" || x == "dxbc") {
                        continue;
                    }
                    let guest = fs::read(&path).unwrap();
                    let Ok(def) = emit::translate(&guest) else { continue };
                    let off = emit::with_w5_e3_stripped_gone(false, || emit::translate(&guest)).unwrap();
                    assert_eq!(def.dxil, off.dxil, "{}: default vs explicit off", path.display());
                    let on = emit::with_w5_e3_stripped_gone(true, || emit::translate(&guest)).unwrap();
                    validate_with_dxv(&on.dxil, &path.display().to_string());
                    if sub == "mesh-shaders" {
                        assert_eq!(def.dxil, on.dxil, "{}: mesh shader unchanged by E3", path.display());
                    }
                }
            }
        }
    }

    if let Some(hot_dir) = std::env::var_os("LARP_HOT_ORACLE_DIR").map(PathBuf::from)
        && hot_dir.is_dir()
    {
        emit::set_host_max_wave(32);
        emit::set_view_heap_limit(999999);
        emit::set_view_title_limit(606782);
        for (stem, expect_e3) in [
            ("ede59e0c382bd4d9", false),
            ("2dc364df5d3278b8", false),
            ("71883e40620a567a", true),
            ("e30970f1727063fd", false),
            ("a53a7977fe762268", false),
        ] {
            let path = hot_dir.join(format!("{stem}.dxbc"));
            if !path.is_file() {
                continue;
            }
            let guest = fs::read(&path).unwrap();
            let base = emit::translate(&guest).unwrap();
            let off = emit::with_w5_e3_stripped_gone(false, || emit::translate(&guest)).unwrap();
            assert_eq!(base.dxil, off.dxil, "{stem}: default vs explicit off");
            let on = emit::with_w5_e3_stripped_gone(true, || emit::translate(&guest)).unwrap();
            validate_with_dxv(&on.dxil, stem);
            if expect_e3 {
                assert_ne!(base.dxil, on.dxil, "{stem}: expected E3 to fire");
            }
        }
    }
}
