//! Compiles D3D12 Memory Allocator and the layer's two C functions over it (`d3d12ma/`), for
//! `src/texheap.rs`. Only a Windows target has D3D12.

fn main() {
    println!("cargo:rerun-if-changed=d3d12ma");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-env-changed=DXC");
    println!("cargo:rustc-check-cfg=cfg(screen_ao_shader)");
    println!("cargo:rerun-if-changed=src/pt/screen_ao.hlsl");
    println!("cargo:rerun-if-changed=src/pt/shaders/pt_common.hlsli");
    let fixtures: [(&str, &[&str]); 2] = [("mesh_record", &["ms", "ps"]), ("mesh_inline_cbv", &["ms", "ps", "cs"])];
    for (name, _) in fixtures {
        println!("cargo:rerun-if-changed=tests/fixtures/mesh_multidraw/{name}.hlsl");
    }
    if let Some(dxc) = std::env::var_os("DXC") {
        // Keep the optional shader out of the shipped PT bytecode manifest.
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        let status = std::process::Command::new(&dxc)
            .args([
                "-nologo",
                "-T",
                "cs_6_6",
                "-E",
                "main",
                "-HV",
                "2021",
                "-O3",
                "-Qstrip_reflect",
                "-Qstrip_debug",
                "-WX",
                "-I",
                "src/pt/shaders",
                "-Fo",
            ])
            .arg(out.join("screen_ao.dxil"))
            .arg("src/pt/screen_ao.hlsl")
            .status()
            .expect("compile screen-space AO");
        assert!(status.success(), "screen-space AO compilation failed");
        println!("cargo:rustc-cfg=screen_ao_shader");
        let dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        for (name, stage) in fixtures.iter().flat_map(|(name, stages)| stages.iter().map(move |stage| (name, stage))) {
            let status = std::process::Command::new(&dxc)
                .args(["-T", &format!("{stage}_6_6"), "-E", stage, "-Fo"])
                .arg(dir.join(format!("{name}_{stage}.dxil")))
                .arg(format!("tests/fixtures/mesh_multidraw/{name}.hlsl"))
                .status().expect("compile mesh parity fixture");
            assert!(status.success(), "mesh parity fixture failed to compile");
        }
        println!("cargo:rustc-cfg=mesh_record_fixture");
    }
    println!("cargo:rustc-check-cfg=cfg(mesh_record_fixture)");
    println!("cargo:rustc-link-arg=/EXPORT:D3D12SDKVersion,DATA");
    println!("cargo:rustc-link-arg=/EXPORT:D3D12SDKPath,DATA");
    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .define("_DISABLE_CONSTEXPR_MUTEX_CONSTRUCTOR", None)
        .include("d3d12ma")
        .file("d3d12ma/D3D12MemAlloc.cpp")
        .file("d3d12ma/shim.cpp")
        .warnings(false)
        .compile("larp_d3d12ma");
    cc::Build::new()
        .file("d3d12ma/seh_guard.c")
        .warnings(false)
        .compile("larp_seh_guard");
}
