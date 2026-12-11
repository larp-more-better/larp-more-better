//! Verification of default-OFF structural translator passes (`W5-RAYQUERY-DEAD-LDS` and `W5-T253-BYPASS`).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;

use larp_shader::emit;
use larp_shader::{Container, DxilProgram, FourCC};

fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn find_tool(name: &str) -> Option<PathBuf> {
    if let Some(tools) = std::env::var_os("LARP_TOOLS") {
        let base = PathBuf::from(tools);
        for sub in [
            base.join("dxc/bin").join(name),
            base.join("bin").join(name),
            base.join("ubuntu/usr/lib/llvm-21/bin").join(name),
            base.join("ubuntu/usr/bin").join(name),
        ] {
            if sub.is_file() {
                return Some(sub);
            }
        }
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|p| p.join(name))
            .find(|p| p.is_file())
    })
}

fn validate_with_dxv(dxil_container: &[u8], label: &str) {
    let c = Container::parse(dxil_container).unwrap_or_else(|e| panic!("{label}: bad DXBC: {e}"));
    let dxil = c
        .part(FourCC::DXIL)
        .unwrap_or_else(|| panic!("{label}: missing DXIL"));
    let prog = DxilProgram::parse(dxil.data).unwrap_or_else(|e| panic!("{label}: bad DXIL: {e}"));
    assert!(prog.bitcode.len() > 4, "{label}: empty bitcode");

    let Some(dxv) = find_tool("dxv") else {
        return;
    };
    let tmp = std::env::temp_dir().join(format!(
        "larp-w5-dxv-{}-{}.dxil",
        std::process::id(),
        blake3_hex(dxil_container)[..12].to_owned()
    ));
    std::fs::write(&tmp, dxil_container).unwrap();
    let out = Command::new(dxv).arg(&tmp).output().unwrap();
    let _ = std::fs::remove_file(&tmp);
    assert!(
        out.status.success(),
        "{label}: dxv failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn disassemble_bitcode_ll(dxil_container: &[u8]) -> Option<String> {
    let dxc = find_tool("dxc")?;
    let tmp_dxil = std::env::temp_dir().join(format!(
        "larp-w5-dump-{}-{}.dxil",
        std::process::id(),
        blake3_hex(dxil_container)[..12].to_owned()
    ));
    std::fs::write(&tmp_dxil, dxil_container).ok()?;
    let mut cmd = Command::new(&dxc);
    if let Some(lib_dir) = dxc.parent().and_then(|p| p.parent()).map(|p| p.join("lib"))
        && lib_dir.is_dir()
    {
        cmd.env("LD_LIBRARY_PATH", lib_dir);
    }
    let out = cmd.arg("-dumpbin").arg(&tmp_dxil).output().ok()?;
    let _ = std::fs::remove_file(&tmp_dxil);
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn w5_rayquery_dead_lds_sound_or_bounds_and_translated_containers() {
    let dead_cs = &include_bytes!("rayquery-dead-lds/dead_lds_cs.bin")[..];
    let dead_off = emit::with_rayquery_dead_lds(false, || emit::translate(dead_cs).unwrap());
    let dead_on = emit::with_rayquery_dead_lds(true, || emit::translate(dead_cs).unwrap());
    validate_with_dxv(&dead_off.dxil, "dead_lds_cs_off");
    validate_with_dxv(&dead_on.dxil, "dead_lds_cs_on");
    assert_ne!(dead_off.dxil, dead_on.dxil);
    if let (Some(ll_off), Some(ll_on)) = (
        disassemble_bitcode_ll(&dead_off.dxil),
        disassemble_bitcode_ll(&dead_on.dxil),
    ) {
        assert!(
            ll_off.contains("[512 x i32]"),
            "expected [512 x i32] in OFF:\n{ll_off}"
        );
        assert!(
            !ll_on.contains("addrspace(3)"),
            "expected 0 B LDS in ON:\n{ll_on}"
        );
    }

    let sparse_cs = &include_bytes!("rayquery-dead-lds/sparse_lds_cs.bin")[..];
    let sparse_off = emit::with_rayquery_dead_lds(false, || emit::translate(sparse_cs).unwrap());
    let sparse_on = emit::with_rayquery_dead_lds(true, || emit::translate(sparse_cs).unwrap());
    validate_with_dxv(&sparse_off.dxil, "sparse_lds_cs_off");
    validate_with_dxv(&sparse_on.dxil, "sparse_lds_cs_on");
    assert_ne!(sparse_off.dxil, sparse_on.dxil);
    if let Some(ll_on) = disassemble_bitcode_ll(&sparse_on.dxil) {
        assert!(
            ll_on.contains("@lds = external addrspace(3) global [1 x i32]"),
            "expected Case 2 compaction of @lds to [1 x i32]:\n{ll_on}"
        );
    }

    let bounded_cs = &include_bytes!("rayquery-dead-lds/bounded_or_lds_cs.bin")[..];
    let bounded_off = emit::with_rayquery_dead_lds(false, || emit::translate(bounded_cs).unwrap());
    let bounded_on = emit::with_rayquery_dead_lds(true, || emit::translate(bounded_cs).unwrap());
    validate_with_dxv(&bounded_off.dxil, "bounded_or_lds_cs_off");
    validate_with_dxv(&bounded_on.dxil, "bounded_or_lds_cs_on");
    assert_ne!(bounded_off.dxil, bounded_on.dxil);
    if cfg!(unix) {
        assert!(
            disassemble_bitcode_ll(&bounded_on.dxil).is_some(),
            "dxc -dumpbin available on Linux"
        );
    }
    if let Some(ll_on) = disassemble_bitcode_ll(&bounded_on.dxil) {
        assert!(
            ll_on.contains("@lds = external addrspace(3) global [4 x i32]"),
            "B2 regression: (min(x, 4) | 4) + 400 must compact @lds to [4 x i32] (404..=407), NOT [1 x i32]:\n{ll_on}"
        );
    }
}

#[test]
fn w5_rayquery_dead_lds_fixtures_cancel_the_lds_readback_with_the_stored_literal() {
    for (name, guest) in [
        (
            "sparse_lds_cs",
            &include_bytes!("rayquery-dead-lds/sparse_lds_cs.bin")[..],
        ),
        (
            "bounded_or_lds_cs",
            &include_bytes!("rayquery-dead-lds/bounded_or_lds_cs.bin")[..],
        ),
    ] {
        let container = Container::parse(guest).unwrap();
        let dxil = container.part(FourCC::DXIL).unwrap().data;
        let text: Vec<String> = larp_shader::native_programs(dxil)
            .unwrap()
            .iter()
            .flat_map(|p| larp_shader::gfx10::decode(&p.patched_code()).unwrap())
            .map(|i| i.text(false))
            .collect();
        assert!(
            text.iter()
                .any(|t| t == "v_xor_b32 v5, lit(0x12345600), v5"),
            "{name} must xor its LDS readback with the stored literal:\n{text:#?}"
        );
        assert!(
            !text.iter().any(|t| t.contains("v255")),
            "{name} reads the never-written v255:\n{text:#?}"
        );
    }
}

#[test]
fn w5_t253_bypass_sinks_desc_waterfall_shift_load_and_validates() {
    assert!(!emit::t253_bypass_enabled());
    let Some(root) = std::env::var_os("LARP_ORACLE_DIR").map(std::path::PathBuf::from) else {
        return;
    };
    let wf_path = root.join("shaders/desc_waterfall.bin");
    if !wf_path.is_file() {
        return;
    }
    emit::set_view_heap_limit(999999);
    emit::set_view_title_limit(606782);
    let wf_bytes = std::fs::read(wf_path).unwrap();
    let wf_off = emit::with_t253_bypass(false, || emit::translate(&wf_bytes).unwrap());
    let wf_def = emit::translate(&wf_bytes).unwrap();
    assert_eq!(wf_off.dxil, wf_def.dxil);
    let wf_on = emit::with_t253_bypass(true, || emit::translate(&wf_bytes).unwrap());
    assert_ne!(wf_off.dxil, wf_on.dxil);
    validate_with_dxv(&wf_on.dxil, "desc_waterfall+t253_bypass");
}


/// Reads mesh `GroupSharedBytesUsed` from a host SM 6.6 `PSV0` part.
fn psv_mesh_groupshared_bytes(dxil_container: &[u8]) -> u32 {
    let c = Container::parse(dxil_container).unwrap();
    let psv = c.part(FourCC::PSV0).unwrap().data;
    u32::from_le_bytes(psv[4..8].try_into().unwrap())
}

#[test]
fn w5_mesh_alloc_v2_synthetic_cases_zero_lds_zero_barrier_and_early_exit() {
    assert!(!emit::mesh_alloc_v2_enabled());

    let refused = [
        ("election-bypass", &include_bytes!("mesh-alloc/election-bypass.bin")[..]),
        ("multiple-requests", &include_bytes!("mesh-alloc/multiple-requests.bin")[..]),
        ("no-request", &include_bytes!("mesh-alloc/no-request.bin")[..]),
        ("wave-branch", &include_bytes!("mesh-alloc/wave-branch.bin")[..]),
        ("wide-declaration", &include_bytes!("mesh-alloc/wide-declaration.bin")[..]),
    ];
    for (name, guest) in refused {
        let def = emit::translate(guest).unwrap();
        let off = emit::with_mesh_alloc_v2(false, || emit::translate(guest).unwrap());
        assert_eq!(def.dxil, off.dxil, "{name}: default vs explicit off");
        let on = emit::with_mesh_alloc_v2(true, || emit::translate(guest).unwrap());
        assert_eq!(on.dxil, off.dxil, "refused case {name} must stay on legacy path");
    }

    let lowered = [
        ("clamp", &include_bytes!("mesh-alloc/clamp.bin")[..]),
        ("dynamic", &include_bytes!("mesh-alloc/dynamic.bin")[..]),
        ("early-out", &include_bytes!("mesh-alloc/early-out.bin")[..]),
        ("elected", &include_bytes!("mesh-alloc/elected.bin")[..]),
        ("field-high-bits", &include_bytes!("mesh-alloc/field-high-bits.bin")[..]),
        ("group-uniform-tri", &include_bytes!("mesh-alloc/group-uniform-tri.bin")[..]),
        ("no-vertices", &include_bytes!("mesh-alloc/no-vertices.bin")[..]),
        ("primitive-attribute", &include_bytes!("mesh-alloc/primitive-attribute.bin")[..]),
        ("reserved-bits", &include_bytes!("mesh-alloc/reserved-bits.bin")[..]),
        ("zero", &include_bytes!("mesh-alloc/zero.bin")[..]),
    ];
    for (name, guest) in lowered {
        let def = emit::translate(guest).unwrap();
        let off = emit::with_mesh_alloc_v2(false, || emit::translate(guest).unwrap());
        assert_eq!(def.dxil, off.dxil, "{name}: default vs explicit off");
        let on = emit::with_mesh_alloc_v2(true, || emit::translate(guest).unwrap());
        assert_ne!(on.dxil, off.dxil, "expected {name} to lower under W5-MESH-ALLOC-V2");
        validate_with_dxv(&on.dxil, name);
        assert_eq!(psv_mesh_groupshared_bytes(&on.dxil), 0, "{name}: expected 0 B groupshared");
        if let Some(ll) = disassemble_bitcode_ll(&on.dxil) {
            assert!(!ll.contains("call void @dx.op.barrier("), "{name}: expected 0 barriers");
            assert!(!ll.contains("addrspace(3)"), "{name}: expected no addrspace(3) global");
        }
    }
}

#[test]
fn w5_mesh_alloc_v2_implicit_read_s_addk_wave_varying_uses_lds_broadcast() {
    let guest = &include_bytes!("mesh-alloc/s-addk-wave-varying.bin")[..];
    let off = emit::with_mesh_alloc_v2(false, || emit::translate(guest).unwrap());
    let on = emit::with_mesh_alloc_v2(true, || emit::translate(guest).unwrap());
    assert_ne!(on.dxil, off.dxil, "s-addk-wave-varying must lower under W5-MESH-ALLOC-V2");
    validate_with_dxv(&off.dxil, "s-addk-wave-varying-off");
    validate_with_dxv(&on.dxil, "s-addk-wave-varying-on");
    assert_eq!(psv_mesh_groupshared_bytes(&on.dxil), 4);
    if let Some(ll) = disassemble_bitcode_ll(&on.dxil) {
        let barriers = ll.matches("call void @dx.op.barrier(").count();
        assert_eq!(barriers, 1, "expected 1 broadcast barrier:\n{ll}");
        assert!(
            ll.contains("[1 x i32] addrspace(3)") || ll.contains("addrspace(3) global [1 x i32]"),
            "expected [1 x i32] addrspace(3) broadcast slot:\n{ll}"
        );
    }
}

fn verify_real_mesh_shader_lowering(
    path: &std::path::Path,
    expected_wave_varying: Option<bool>,
) -> bool {
    let fname = path.file_name().unwrap().to_str().unwrap();
    let bytes = std::fs::read(path).unwrap();
    let def = emit::translate(&bytes).unwrap();
    let off = emit::with_mesh_alloc_v2(false, || emit::translate(&bytes).unwrap());
    assert_eq!(def.dxil, off.dxil, "{fname}: default vs explicit off");
    let on = emit::with_mesh_alloc_v2(true, || emit::translate(&bytes).unwrap());
    assert_ne!(on.dxil, off.dxil, "{fname} must be covered by W5-MESH-ALLOC-V2");
    validate_with_dxv(&on.dxil, fname);

    let gs_bytes = psv_mesh_groupshared_bytes(&on.dxil);
    let is_wave_varying = match gs_bytes {
        0 => false,
        4 => true,
        other => panic!("{fname}: unexpected groupshared bytes {other} under W5-MESH-ALLOC-V2"),
    };
    if let Some(expect_wv) = expected_wave_varying {
        assert_eq!(is_wave_varying, expect_wv, "{fname}: expected wave_varying={expect_wv}");
    }
    if let Some(ll) = disassemble_bitcode_ll(&on.dxil) {
        let barriers = ll.matches("call void @dx.op.barrier(").count();
        if is_wave_varying {
            assert_eq!(barriers, 1, "{fname}: expected 1 broadcast barrier");
        } else {
            assert_eq!(barriers, 0, "{fname}: expected 0 barriers");
            assert!(!ll.contains("addrspace(3)"), "{fname}: expected no addrspace(3) LDS");
        }
        assert!(ll.matches("ret void").count() >= 2, "{fname}: expected early-exit ret void");
    }

    let composed = emit::with_mesh_alloc_v2(true, || {
        emit::with_mesh_f16_intrinsic_sram(true, || {
            emit::with_t253_bypass(true, || emit::translate(&bytes).unwrap())
        })
    });
    validate_with_dxv(&composed.dxil, &format!("{fname}+w6f16+w5"));
    is_wave_varying
}

#[test]
fn w5_mesh_alloc_v2_covers_all_24_real_mesh_shaders_with_exact_uniformity_split() {
    let Some(root) = std::env::var_os("LARP_ORACLE_DIR").map(PathBuf::from) else { return };
    let mesh_dir = root.join("mesh-shaders");
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&mesh_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "dxbc"))
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            !matches!(name, "mesh-fd08d25a8c755b78.dxbc" | "fd08d25a8c755b78.dxbc")
        })
        .collect();
    entries.sort();
    assert_eq!(entries.len(), 24);

    let expected_wave_varying = BTreeSet::from([
        "mesh-104a6d450b9eba4c.dxbc",
        "mesh-13c2c4b9fc50b811.dxbc",
        "mesh-bfad5462e79ed5db.dxbc",
        "mesh-c5993b45f91d5868.dxbc",
    ]);

    let mut uniform_zero_lds = 0usize;
    let mut wave_varying_broadcast = 0usize;

    for path in &entries {
        let fname = path.file_name().unwrap().to_str().unwrap();
        let expect_wv = expected_wave_varying.contains(fname);
        if verify_real_mesh_shader_lowering(path, Some(expect_wv)) {
            wave_varying_broadcast += 1;
        } else {
            uniform_zero_lds += 1;
        }
    }

    assert_eq!(uniform_zero_lds, 20);
    assert_eq!(wave_varying_broadcast, 4);

    let fd08_path = ["mesh-fd08d25a8c755b78.dxbc", "fd08d25a8c755b78.dxbc"]
        .into_iter()
        .map(|name| mesh_dir.join(name))
        .find(|p| p.is_file());
    if let Some(path) = fd08_path {
        let _is_wv = verify_real_mesh_shader_lowering(&path, None);
    }
}
