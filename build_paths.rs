// Cargo runs the build scripts in apps/* and crates/* two levels below the
// workspace. It can reuse the compiled script in another checkout, so read
// the manifest directory at run time. Don't canonicalize it: on Windows
// that can turn an ordinary include path into a verbatim path for clang-cl.
pub fn workspace_root() -> std::path::PathBuf {
    let mut path = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo sets CARGO_MANIFEST_DIR"),
    );
    assert!(
        path.pop() && path.pop(),
        "expected a package under apps/ or crates/"
    );
    path
}
