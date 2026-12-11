//! `LARP_SHADER_SOURCES`: the AST token digest of the translator's non-test
//! sources (`src_hash.rs`, `larp_shader::SOURCES_DIGEST`), excluding the data
//! files of the rules by hash (`emit/by_hash/*.rs`, `emit/sites/table.rs`) and
//! test-only `#[cfg(test)]` modules (`emit/buffer_tests.rs`, `ir/tests.rs`).

#[path = "src_hash.rs"]
mod src_hash;

use std::path::{Path, PathBuf};

fn sources(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(root.join(dir))
        .expect("larp-shader sources")
        .map(|e| e.expect("larp-shader source entry").path())
        .collect();
    entries.sort();
    for path in entries {
        let rel = path.strip_prefix(root).expect("under the root").to_path_buf();
        let name = rel.to_string_lossy().replace('\\', "/");
        if path.is_dir() {
            if name != "src/emit/by_hash" {
                sources(root, &rel, out);
            }
        } else if name.ends_with(".rs")
            && name != "src/emit/sites/table.rs"
            && name != "src/emit/buffer_tests.rs"
            && name != "src/ir/tests.rs"
        {
            out.push(rel);
        }
    }
}

fn main() {
    println!("cargo:rerun-if-changed=src");
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    sources(&root, Path::new("src"), &mut files);
    let digest = src_hash::digest(&root, &files).expect("larp-shader sources read");
    println!("cargo:rustc-env=LARP_SHADER_SOURCES={digest}");
}
