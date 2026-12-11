//! Checks for shadow-mask atlas guardrails in `by_hash/whole.rs` and optional
//! local replacement shaders supplied via `LARP_SHADERS_DIR`.
//!
//! Per `ASSET-POLICY.md`, raw console RDNA2 instruction patches in
//! `by_hash/code.rs` and replacement `.hlsl` files under `shaders/replace/`
//! are not stored in this repository. Tests that inspect `.hlsl` sources run
//! automatically when `LARP_SHADERS_DIR` points to a local shader pack and
//! skip cleanly otherwise.

use std::path::{Path, PathBuf};

fn replace_dir() -> PathBuf {
    std::env::var_os("LARP_SHADERS_DIR")
        .filter(|d| !d.is_empty())
        .map(|d| PathBuf::from(d).join("replace"))
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace"))
}

fn has_hlsl(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("hlsl"))
}

#[test]
fn replacements_keep_the_visibility_in_the_high_bits() {
    let dir = replace_dir();
    if !has_hlsl(&dir) {
        return;
    }
    for hash in [
        "96ccb14ef981fd85",
        "0e64f14fae060d04",
        "002e93a6cc2aa355",
        "07c93bfb77fecebb",
        "dbdbf36298727135",
        "b1eb5db361c10621",
        "c07823591d4c66c0",
    ] {
        let text = std::fs::read_to_string(dir.join(format!("{hash}.compute.hlsl"))).unwrap();
        let code: Vec<&str> = text
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect();
        let stores = code.iter().filter(|l| l.contains("mad(63.0f")).count();
        let ours = code
            .iter()
            .filter(|l| l.contains("mad(63.0f") && l.contains("<< 2u) |"))
            .count();
        assert!(
            stores > 0 && stores == ours,
            "{hash}: {ours} of {stores} stores ours"
        );
        let class_at_6 = code.iter().any(|l| l.contains(">> 6u) & 3u"));
        assert!(!class_at_6, "{hash} reads the class at bit 6");
    }
}

#[test]
fn shadow_ladder_guardrails_intact() {
    let whole = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/by_hash/whole.rs"),
    )
    .unwrap();
    assert!(
        !whole.to_ascii_lowercase().contains("f0c9"),
        "HARD BAN violated: 0xf0c9 must never be added to whole.rs"
    );
    assert!(
        whole.contains("(0x2620_6188_6907_2a85, Rule::WaveWide)"),
        "#2941/#432 fix missing for 0x2620_6188_6907_2a85"
    );
    assert!(
        whole.contains("(0xeb9a_057a_81d1_8c42, Rule::WaveWide)"),
        "c4ed47e WaveWide missing for 0xeb9a_057a_81d1_8c42"
    );

    let dir = replace_dir();
    if !has_hlsl(&dir) {
        return;
    }
    for hash in ["0e64f14fae060d04", "96ccb14ef981fd85"] {
        let s = std::fs::read_to_string(dir.join(format!("{hash}.compute.hlsl"))).unwrap();
        let barriers = s.matches("GroupMemoryBarrierWithGroupSync()").count();
        assert!(barriers >= 6, "{hash}: expected >=6 c4ed47e LDS barriers, found {barriers}");
    }
    for hash in ["b1eb5db361c10621", "c07823591d4c66c0"] {
        let s = std::fs::read_to_string(dir.join(format!("{hash}.compute.hlsl"))).unwrap();
        let nibbles = s.matches("17u * uint(mad(15.0f").count();
        assert_eq!(nibbles, 2, "{hash}: expected 2 EP6XM 4-wide nibble guards, found {nibbles}");
    }
}
