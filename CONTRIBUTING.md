# Contributing

Thank you for contributing. All contributions are licensed under **GPL-3.0-or-later** (`LICENSE`) and must strictly follow [`ASSET-POLICY.md`](ASSET-POLICY.md).

## Pull Request Rules

1. **Zero game assets or proprietary binaries.** Never commit `.exe`, `.dll`, `.pdb`, game files, dumps, raw title machine code, or game-derived replacement shaders (`shaders/replace/*.hlsl`, `*.hlsli`, `*.views`, `*.interface`, `*.dxil`, `*.cso`).
2. **Keep PRs focused and verifiable.** Run the policy check and workspace test suite before opening a PR:
   ```sh
   bash scripts/check-policy.sh
   cargo test --workspace
   cargo check --workspace --features diagnostics
   cargo build --release -p larp
   ```
3. **Preserve PSO blob scoping.** Native Windows PSO blobs in `crates/larp-gpu/src/pipeline/blobs.rs` must remain scoped by adapter, driver version, and PIX mode (`legacy_windows_blobs_are_ignored_and_incomplete_identity_reuses_only_memory` must pass).
4. **Respect shader cache identity.** Any new module under `crates/larp-shader/src/` outside `emit/by_hash/*.rs` and `emit/sites/table.rs` must be listed in `larp_shader::sources()` (`crates/larp-shader/src/lib.rs`).
5. **Respect third-party licensing.** Document any newly vendored or ported third-party code in [`THIRD-PARTY.md`](THIRD-PARTY.md) with exact upstream license headers and GPL-3.0 §5(a) modification notices.
