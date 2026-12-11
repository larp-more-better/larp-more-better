# Asset Policy

**Nothing derived from any proprietary game or console title is stored in this repository
or bundled in its release archives.** All title data, replacement shaders, and third-party
runtime DLLs are supplied externally by the user on their own machine.

## Strictly Prohibited

The following must never be committed to git or packaged in release zips:

- **Game assets:** models, textures, shaders, audio, video, text, archives, dumps, or captures.
- **Game executables or copied title machine-code stretches:** binaries, data sections,
  extracted tables, or unchanged surrounding console GPU instruction stretches copied from
  any title shader.
- **Game-derived replacement shaders:** `shaders/replace/*.hlsl`, `*.hlsli`, `*.views`,
  `*.interface`, `*.dxil`, and `*.cso`. Only `shaders/replace/README.md` is tracked.
- **Proprietary third-party redistributable DLLs:** DirectX 12 Agility SDK (`D3D12Core.dll`),
  Visual C++ Runtime, NVIDIA DLSS/Streamline DLLs, AMD FSR DLLs, or `SDL3.dll`. Users can
  fetch official publisher DLLs directly from Microsoft, libsdl-org, AMD, and NVIDIA via
  `scripts/fetch-runtime-deps.ps1`.

## Allowed in This Repository

- Original and upstream open-source Rust/C/C++ source code (`GPL-3.0-or-later` and
  compatible permissive dependencies listed in [`THIRD-PARTY.md`](THIRD-PARTY.md)).
- Build identities (executable BLAKE3 hashes), per-build hook offsets, byte-pattern
  signatures, and shader-hash rule selectors (`by_hash/whole.rs`, `rules.rs`, etc.) that
  contain no title assets.
- Surgical original `GPL-3.0-or-later` interoperability patches in
  `crates/larp-shader/src/emit/by_hash/code.rs`, `defrag_scan.rs`, and `fog_tile_bounds.rs`:
  - `code.rs` holds strictly minimal 1–11 word original patch instructions (such as single-word
    `s_nop`, lane-operand fixes, indirect dispatch dimension fixes, and branchless arithmetic
    rewrites) with **zero copied unchanged surrounding title instruction stretches**.
  - `defrag_scan.rs` holds an original hand-written single-lane scan routine replacing a
    console wave64 cross-lane scan for wave32 hosts.
  - `fog_tile_bounds.rs` holds an original 3-word tile-bounds guard with its unit test in
    `crates/larp-shader/tests/fog_tile_bounds.rs`.
- Open-source host shaders explicitly allowlisted and credited in `THIRD-PARTY.md`:
  - `crates/larp-gpu/src/nis/NIS_Main.hlsl` (NVIDIA Image Scaling SDK, `MIT`)
  - `crates/larp-gpu/src/mvfg.hlsl` (ported from `Swordpdf/ps5-mvfg`, `GPL-3.0`)
- Small synthetic compiler unit-test binaries (`<= 8 KiB` each) under `crates/larp-shader/tests/`
  constructed to test translator passes in isolation.

## Format-Tables Disclosure (`bcpack-tables.bin`)

Following the disclosure model established by `RicerBoy/DropItLikeItsHot` (`larp-dilih`):

- **`crates/larp-formats/src/bcpack-tables.bin`** (`77,982` bytes) holds the constant tables
  of the **BCPack** texture-compression format (128 static rANS entropy models, index rank
  tables, BC7 control codes, and per-format block dictionaries).
- A BCPack stream cannot be decoded without these exact format constants, and they cannot be
  derived from the stream alone.
- These tables are format constants rather than our original work, and the repository's
  `GPL-3.0-or-later` license does not cover them. No other binary table exception is permitted.

## Replacement Shaders (`LARP_SHADERS_DIR` & `LARP_SHADER_REPLACE`)

- **Build time:** `apps/larp/build.rs` reads `LARP_SHADERS_DIR` (expecting a `replace/`
  subdirectory inside it). When `LARP_SHADERS_DIR` is unset and `shaders/replace/` contains
  no `.hlsl`/`.views`/`.interface` files, the build emits a warning and skips shader
  compilation so `cargo build` succeeds cleanly with zero game assets.
- **Runtime:** `larp.exe` loads user-supplied compiled `.dxil`/`.views`/`.interface` files
  from `LARP_SHADER_REPLACE=<path>` or from a `shader-replace/` directory beside `larp.exe`.

## Automated Enforcement

1. `.gitignore` excludes `shaders/replace/*.hlsl`, `*.hlsli`, `*.views`, `*.interface`,
   `*.dxil`, `*.cso`, `*.dll`, `*.exe`, `*.wpix`, `*.jsonl`, and `*.zip`.
2. `bash scripts/check-policy.sh` verifies the repository tree (including the surgical patch
   word-count budget on `by_hash/code.rs`, `defrag_scan.rs`, and `fog_tile_bounds.rs`) and
   `--zip <file>` verifies packaged release archives in CI (`.github/workflows/ci.yml` and
   `release.yml`) and locally.
