## Summary
<!-- Briefly explain what this PR fixes or improves. -->

## Shader / Pipeline Cache Impact
- [ ] **NONE** — does not touch `crates/larp-shader/` or blob keys
- [ ] **FULL / PARTIAL** — touches `crates/larp-shader/` (note `sources()` update if adding modules)

## Verification
- [ ] `bash scripts/check-policy.sh` passes
- [ ] `cargo test --workspace` passes
- [ ] `cargo check --workspace --features diagnostics` passes
- [ ] `cargo build --release -p larp` succeeds

## Asset Policy & Licensing
- [ ] Zero game-derived shaders, raw title machine code, dumps, `.exe`, or `.dll` files (`ASSET-POLICY.md`)
- [ ] Any third-party code or attribution updated in `THIRD-PARTY.md` under `GPL-3.0-or-later`
