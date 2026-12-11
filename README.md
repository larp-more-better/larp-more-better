# larp (`v0.2.4`)

[![CI](https://github.com/larp-more-better/larp-more-better/actions/workflows/ci.yml/badge.svg)](https://github.com/larp-more-better/larp-more-better/actions/workflows/ci.yml) [![License: GPL-3.0-or-later](https://img.shields.io/badge/License-GPL--3.0--or--later-blue.svg)](LICENSE)

[**Releases**](https://github.com/larp-more-better/larp-more-better/releases) · [**Max Performance Guide (`MAX-PERFORMANCE.md`)**](MAX-PERFORMANCE.md) · [**Asset Policy**](ASSET-POLICY.md) · [**Third-Party Notices**](THIRD-PARTY.md)

> **IMPORTANT — Will NOT work on its own:** This repository and its releases ship **only `larp.exe`, `fetch-runtime-deps.ps1`, and source code** (just as the original CNF `larp` source did not bundle third-party DLLs or game shaders). To run it, you MUST supply both **(1) runtime DLLs** (drop `larp.exe` into an existing `larp` folder or run `.\fetch-runtime-deps.ps1` to pull official Microsoft/SDL/AMD/NVIDIA SDK DLLs) **AND (2) a `shader-replace\` folder obtained separately** beside `larp.exe` (`LARP_SHADER_REPLACE`, or `LARP_SHADERS_DIR` at build time — see [`ASSET-POLICY.md`](ASSET-POLICY.md)).

## Zero-Config Max Performance

All verified performance wins (`W4-LOAD-VECTORIZE-ALIGN`, `W9-PR2692`, `LARP_W10_BG_TAME`, and `LARP_DLSS_PRESET=K`) are **ON by default** — just drop `larp.exe` in and run it. See [`MAX-PERFORMANCE.md`](MAX-PERFORMANCE.md) for variant selection (`znver5` vs `x86_64-v3`), `nv-profile`, and overrides.

## Credits & License (`GPL-3.0-or-later`, modified `2026-12-10`)

Modified derivative licensed under the **GNU General Public License v3.0 or later** ([`LICENSE`](LICENSE)). Built on the work of:

- `Marvisak/VIctory`, original CNF `larp`, `larpcity/larp` (and ported PRs)
- `dasidk/bandaid` (`dsvk/bandaid`), `RicerBoy/DropItLikeItsHot` (`larp-dilih`)
- `Bad3r/larp`, `metrofico/larp`, `ReTerryDavis/ReVIctory`, `Swordpdf/ps5-mvfg`
- `TrustNo1/Darner`, `skuza-oss/vodka`, `DelusionFix`, `VIctory-xmem`

Full per-project credits, PR attributions, and vendored library licenses: [`THIRD-PARTY.md`](THIRD-PARTY.md).

## Build from Source

```sh
bash scripts/check-policy.sh && cargo test --workspace
cargo build --release --target x86_64-pc-windows-msvc -p larp --bin larp
CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS="-C target-cpu=znver5" cargo build --profile release-znver5 --target x86_64-pc-windows-msvc -p larp --bin larp
```
