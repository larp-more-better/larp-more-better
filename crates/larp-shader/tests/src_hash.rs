//! `src_hash.rs`: what of the translator's sources the kept translations
//! key on (`larp_shader::SOURCES_DIGEST`, made by `build.rs`). An edit to a
//! comment, a doc comment, the layout, the line ends or a test keeps the
//! key; an edit to the code makes a new one.

#[path = "../src_hash.rs"]
mod src_hash;

use std::path::{Path, PathBuf};

use src_hash::canonical;

fn form(text: &str) -> String {
    canonical(text).unwrap_or_else(|e| panic!("does not parse ({e}):\n{text}"))
}

#[test]
fn comments_doc_comments_layout_and_line_ends_do_not_count() {
    let plain = "fn f(x: u32) -> u32 { x + 1 }\nconst S: &str = \"a\nb\";\n";
    // No comma after the last parameter: that one is a token, and counts.
    let dressed = "//! The module.\r\n\r\n/// What `f` does.\r\n#[doc = \"More.\"]\r\n// A note.\r\nfn f(\r\n    x: u32 /* in line */\r\n) -> u32 {\r\n    x + 1 // at the end\r\n}\r\n\r\nconst S: &str = \"a\r\nb\";\r\n";
    assert_eq!(form(plain), form(dressed));
}

#[test]
fn items_under_cfg_test_do_not_count() {
    let plain = "struct S;\nimpl S { fn a(&self) {} }\ntrait T { fn b(&self); }\nmod m { pub fn c() {} }\n";
    let tested = "\
        #[cfg(test)]\nuse std::fmt;\n\
        struct S;\n\
        impl S {\n    fn a(&self) {}\n    #[cfg(test)]\n    fn only_tests(&self) {}\n}\n\
        trait T {\n    fn b(&self);\n    #[cfg(test)]\n    fn only_tests(&self) {}\n}\n\
        mod m {\n    pub fn c() {}\n    #[cfg(test)]\n    mod tests {\n        #[test]\n        fn c_runs() { super::c() }\n    }\n}\n\
        #[cfg(test)]\nmod tests {\n    #[test]\n    fn it() { assert_eq!(1 + 1, 2); }\n}\n";
    assert_eq!(form(plain), form(tested));
}

#[test]
fn code_strings_and_other_conditions_count() {
    let base = form("fn f() -> u32 { g(\"a\") + 1 }\n");
    for changed in [
        // A value, a string's contents, an operator, a name.
        "fn f() -> u32 { g(\"a\") + 2 }\n",
        "fn f() -> u32 { g(\"b\") + 1 }\n",
        "fn f() -> u32 { g(\"a\") - 1 }\n",
        "fn f() -> u32 { h(\"a\") + 1 }\n",
        // An attribute that is no doc comment.
        "#[inline]\nfn f() -> u32 { g(\"a\") + 1 }\n",
        // Items under a condition that is not `test` alone are code.
        "fn f() -> u32 { g(\"a\") + 1 }\n#[cfg(not(test))]\nfn k() {}\n",
        "fn f() -> u32 { g(\"a\") + 1 }\n#[cfg(all(test, windows))]\nfn k() {}\n",
        "fn f() -> u32 { g(\"a\") + 1 }\n#[cfg(feature = \"diagnostics\")]\nfn k() {}\n",
    ] {
        assert_ne!(base, form(changed), "kept the key:\n{changed}");
    }
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The translator's sources as `tests/sources.rs` tells them from the
/// rules' data files (by what a data file begins with, not by where it
/// is, which is how `build.rs` leaves them out), as paths under the
/// package's root, sorted as `build.rs` sorts them.
fn keyed_sources(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    files.sort();
    files
        .into_iter()
        .filter(|path| {
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            rel != "src/emit/buffer_tests.rs"
                && rel != "src/ir/tests.rs"
                && !std::fs::read_to_string(path).unwrap().starts_with("// The entries of ")
        })
        .map(|path| path.strip_prefix(root).unwrap().to_path_buf())
        .collect()
}

/// A source that does not parse would go into the digest as its text, and
/// its comments and tests would count again without a word.
#[test]
fn every_keyed_source_parses() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let unparsed: Vec<String> = keyed_sources(root)
        .iter()
        .filter_map(|file| {
            let text = std::fs::read_to_string(root.join(file)).unwrap();
            canonical(&text).err().map(|e| format!("{}: {e}", file.display()))
        })
        .collect();
    assert!(unparsed.is_empty(), "sources that do not parse: {unparsed:#?}");
}

/// The digest `build.rs` made is the one of exactly the translator's
/// sources: a file its walk left out or took in wrongly shows here.
#[test]
fn the_digest_is_of_every_source_but_the_data_entries() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let files = keyed_sources(root);
    assert_eq!(files.len(), larp_shader::sources().len());
    assert_eq!(src_hash::digest(root, &files).unwrap(), larp_shader::SOURCES_DIGEST);
}

/// The same over the translator's own files: each keeps its form with its
/// line ends turned over, a comment and a test module added, and loses it
/// to one added constant.
#[test]
fn every_keyed_source_keeps_its_form_through_comments_tests_and_line_ends() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for file in keyed_sources(root) {
        let text = std::fs::read_to_string(root.join(&file)).unwrap();
        let name = file.display();
        let base = form(&text);
        let turned = if text.contains("\r\n") {
            text.replace("\r\n", "\n")
        } else {
            text.replace('\n', "\r\n")
        };
        assert_eq!(base, form(&turned), "{name}: its line ends count");
        let dressed =
            format!("{text}\n// A note.\n#[cfg(test)]\nmod src_hash_probe {{\n    #[test]\n    fn runs() {{}}\n}}\n");
        assert_eq!(base, form(&dressed), "{name}: a comment and a test count");
        let changed = format!("{text}\nconst SRC_HASH_PROBE: u32 = 1;\n");
        assert_ne!(base, form(&changed), "{name}: a constant added does not count");
    }
}
