#[path = "../../../build_paths.rs"]
mod build_paths;

#[test]
fn cached_build_script_uses_the_current_checkout() {
    use std::{env, path::PathBuf, process::Command};

    // Run the same binary with a different manifest directory. Use a child
    // rather than changing the environment of the other tests.
    let moved = env::temp_dir().join("relocated workspace");
    let manifest = moved.join("crates").join("larp-deflate");
    if let Some(expected) = env::var_os("LARP_TEST_MOVED_ROOT") {
        assert_eq!(build_paths::workspace_root(), PathBuf::from(expected));
        return;
    }
    let status = Command::new(env::current_exe().unwrap())
        .env("CARGO_MANIFEST_DIR", manifest)
        .env("LARP_TEST_MOVED_ROOT", &moved)
        .args(["--exact", "cached_build_script_uses_the_current_checkout"])
        .status()
        .unwrap();
    assert!(status.success());
}
