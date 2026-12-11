use std::fs;
use std::path::Path;

/// Strip `//` line comments and `/* ... */` block comments from HLSL source.
fn strip_hlsl_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut in_block = false;
    while i < bytes.len() {
        if in_block {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                in_block = false;
                i += 2;
            } else {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            in_block = true;
            i += 2;
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

#[test]
fn shaders_replace_no_u252_rt_count_pcie_atomics() {
    let dir = std::env::var_os("LARP_SHADERS_DIR")
        .filter(|d| !d.is_empty())
        .map(|d| std::path::PathBuf::from(d).join("replace"))
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace"));
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    let mut hlsl_count = 0usize;

    for entry in entries {
        let path = entry.unwrap().path();
        let ext = path.extension().and_then(|s| s.to_str());
        if !matches!(ext, Some("hlsl" | "hlsli")) {
            continue;
        }
        if ext == Some("hlsl") {
            hlsl_count += 1;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let raw = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {name}: {e}"));
        let live = strip_hlsl_comments(&raw);

        for (line_idx, line) in live.lines().enumerate() {
            let line_no = line_idx + 1;
            assert!(
                !line.contains("u252"),
                "{name}:{line_no}: live non-comment code references u252 PCIe counter UAV"
            );
            assert!(
                !line.contains("rt_counts"),
                "{name}:{line_no}: live non-comment code references rt_counts buffer"
            );
            assert!(
                !line.contains("RT_COUNTS_AT"),
                "{name}:{line_no}: live non-comment code references RT_COUNTS_AT"
            );
            if line.contains("void rt_count") {
                assert_eq!(
                    line.trim(),
                    "void rt_count(uint i, bool lanes) {}",
                    "{name}:{line_no}: rt_count must remain an empty no-op stub"
                );
            }
        }
    }

    // Zero-asset repository ships no replacement .hlsl files (ASSET-POLICY.md);
    // validate local packs automatically whenever LARP_SHADERS_DIR is supplied.
    if hlsl_count == 0 {
        return;
    }
}
