# larp (`v0.2.5`)

[![CI](https://github.com/larp-more-better/larp-more-better/actions/workflows/ci.yml/badge.svg)](https://github.com/larp-more-better/larp-more-better/actions/workflows/ci.yml) [![License: GPL-3.0-or-later](https://img.shields.io/badge/License-GPL--3.0--or--later-blue.svg)](LICENSE)

[**Releases**](https://github.com/larp-more-better/larp-more-better/releases) · [**Setup Guide**](docs/setup-and-quickstart.md) · [**Max Performance Guide**](MAX-PERFORMANCE.md) · [**Asset Policy**](ASSET-POLICY.md) · [**Third-Party Notices**](THIRD-PARTY.md)

## Quick Start (No Coding Needed)

1. **Download & extract:** Grab the ZIP from [**Releases**](https://github.com/larp-more-better/larp-more-better/releases), extract the whole ZIP to a normal folder (like `C:\Larp\`), and double-click **`PLAY.bat`**.
2. **Already have Larp / LarpCity / Bandaid / VODKA?** `PLAY.bat` automatically finds your existing `larp.exe` install and offers to back it up (`larp.exe.bak`) and replace it with your explicit `[Y/N]` permission (or you can manually drop `larp.exe` into your `Larp\bin\` folder).
3. **Fresh install?** Pick **`[F]`** in `PLAY.bat` — it automatically downloads the official runtime DLLs, copies `shader-replace\` (1-click if detected, or launches with the built-in translator), picks your game folder once, offers the one-time NVIDIA fix, and launches. *(Press `S` at startup or run `PLAY.bat --setup` anytime to change settings.)*

> **Zero-Asset Notice ([`ASSET-POLICY.md`](ASSET-POLICY.md)):** This repository and its release zips ship **only `larp.exe`, `PLAY.bat`, `play.ps1`, `fetch-runtime-deps.ps1`, and documentation/source** — zero game assets, zero game shaders, and zero third-party DLLs. `PLAY.bat` (via `fetch-runtime-deps.ps1`) pulls official Microsoft, SDL, AMD, and NVIDIA SDK DLLs directly from their publishers and lets you copy your own `shader-replace\` folder (or launch with the built-in translator).

## Zero-Config Max Performance

All verified performance wins (`W4-LOAD-VECTORIZE-ALIGN`, `W9-PR2692`, `LARP_W10_BG_TAME`, and `LARP_DLSS_PRESET=K`) are **ON by default** — just double-click `PLAY.bat` or drop `larp.exe` into an existing `Larp\bin\` folder. See [`MAX-PERFORMANCE.md`](MAX-PERFORMANCE.md) for variant selection (`znver5` vs `x86_64-v3`), `nv-profile`, and overrides, and [`docs/setup-and-quickstart.md`](docs/setup-and-quickstart.md) for save migration and troubleshooting.

## Credits & License (`GPL-3.0-or-later`, modified `2026-12-11`)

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
