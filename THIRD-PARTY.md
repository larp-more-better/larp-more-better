# Third-Party Notices & Upstream Attribution

This repository is distributed under the **GNU General Public License v3.0 or later**
(`GPL-3.0-or-later`; see [`LICENSE`](LICENSE)). Pursuant to GPL-3.0 §5(a), this file
documents the upstream projects, community forks, pull requests, and vendored libraries
upon which this codebase builds or depends.

---

## Upstream Projects & Community Forks (`GPL-3.0-or-later`)

- **Original CNF `larp`** (`GPL-3.0-or-later`) — foundational Xbox Series translation layer,
  D3D12 host runtime, HLE modules, and GFX10-to-DXIL shader translator.
- **`Marvisak/VIctory`** (`GPL-3.0-or-later`) — upstream architecture and runtime heritage.
- **`larpcity/larp`** (`gamingwithhomie/larp`, `GPL-3.0-or-later`) — community maintenance
  fork and ported upstream pull requests, including shader/compiler/GPU/runtime fixes and
  optimizations from PRs `#2692`, `#3260`, `#3261`, `#3510`, `#3531`, `#3825`, `#3854`,
  `#3883`, `#3887`, `#3908`, `#4367`, and related upstream batches (`#376`, `#590`, `#641`,
  `#770`, `#819`, `#871`, `#887`, `#897`, `#1007`, `#1554`, `#1607`, `#2100`, `#2586`,
  `#2806`, `#2918`, `#2941`, `#3259`).
- **`dasidk/bandaid` / `dsvk/bandaid`** (`GPL-3.0-or-later`) — `crates/larp-opus`,
  `crates/larp-gpu/src/copyslab.rs`, `onemaker.rs`, `bufahead.rs`, `pieces.rs`, `pager.rs`,
  `crates/larp-hle/src/modules/apu.rs`, `dsp.rs`, DRED diagnostics, and `nvprofile`
  NVIDIA driver shader-heap profile integration.
- **`RicerBoy/DropItLikeItsHot` (`larp-dilih`)** (`GPL-3.0-or-later`) — zero-game-asset
  repository policy model (`ASSET-POLICY.md`), `LARP_SHADERS_DIR` build-script pattern
  (`apps/larp/build.rs`), partitioned FFT overlap-save DSP (`dsp.rs` / `dsp_fft.rs`), and
  `copyslab`/`onemaker` lineage.
- **`Bad3r/larp`** (`GPL-3.0-or-later`) — shader translator and runtime improvements.
- **`metrofico/larp`** (`GPL-3.0-or-later`) — shader/runtime contributions.
- **`ReTerryDavis/ReVIctory`** (`GPL-3.0-or-later`) — DirectStorage queue ordering and
  runtime contributions.
- **`Swordpdf/ps5-mvfg`** (`GPL-3.0`) — motion-vector frame generation algorithm ported to
  `crates/larp-gpu/src/mvfg.hlsl` and `crates/larp-gpu/src/mvfg.rs`.
- **`TrustNo1/Darner`** (`GPL-3.0`) — native mouse camera look hook, map mouse, and
  DirectStorage environment variable conventions (`callhook.rs`, `mousehook.rs`,
  `mapmouse.rs`, `dstorage.rs`).
- **`skuza-oss/vodka`** (`GPL-3.0-or-later`) — D3D12 shader-replacement refusal fallback to
  the unreplaced translation (`crates/larp-gpu/src/pipeline.rs` and
  `crates/larp-gpu/src/pipeline/host.rs`, commit `490597c`).
- **`DelusionFix`** (`GPL-3.0-or-later`) — upstream community compatibility fixes.
- **`VIctory-xmem`** (`GPL-3.0-or-later`) — memory and streaming research lineage.

---

## Reference-Only Non-Copied Material

- **`ivall/xcl`** (`GPL-2.0-only`) — consulted for public hardware/format understanding only.
  **No source code from `ivall/xcl` has been copied into this repository**, preserving
  unencumbered `GPL-3.0-or-later` licensing.

---

## Vendored & Adapted Third-Party Libraries

### 1. Xiph.Org `libopus` 1.5.2 (`BSD-3-Clause`)

Vendored in `third-party/opus-1.5.2/` and wrapped by `crates/larp-opus/`. Full license text
is in `third-party/opus-1.5.2/COPYING`:

```text
Copyright 2001-2023 Xiph.Org, Skype Limited, Octasic,
                    Jean-Marc Valin, Timothy B. Terriberry,
                    CSIRO, Gregory Maxwell, Mark Borgerding,
                    Erik de Castro Lopo, Mozilla, Amazon

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

- Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.

- Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

- Neither the name of Internet Society, IETF or IETF Trust, nor the
names of specific contributors, may be used to endorse or promote
products derived from this software without specific prior written
permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER
OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

### 2. AMD D3D12 Memory Allocator (`d3d12ma`, `MIT`)

Vendored in `crates/larp-gpu/d3d12ma/` (see `crates/larp-gpu/d3d12ma/LICENSE.txt` and
`NOTICES.txt`):

```text
Copyright (c) 2019-2026 Advanced Micro Devices, Inc. All rights reserved.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
```

### 3. NVIDIA Image Scaling SDK v1.0.3 (`NIS`, `MIT`)

Vendored in `crates/larp-gpu/src/nis/` (`NIS_Main.hlsl`, `NIS_Scaler.h`):

```text
The MIT License (MIT)

Copyright (c) 2022 NVIDIA CORPORATION & AFFILIATES. All rights reserved.

Permission is hereby granted, free of charge, to any person obtaining a copy of
this software and associated documentation files (the "Software"), to deal in
the Software without restriction, including without limitation the rights to
use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software is furnished to do so,
subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS
FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER
IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

### 4. AMD `addrlib` (Mesa `src/amd/addrlib`, `MIT`)

The tiled RDNA2/GFX10.3 texture address-calculation logic in
`crates/larp-formats/src/texture.rs` follows AMD's `addrlib` algorithm as shipped in Mesa
(`src/amd/addrlib`), licensed under the MIT License (Copyright Advanced Micro Devices, Inc.).

### 5. Valve / Mesa ACO Opcode Tables (`MIT`)

`crates/larp-shader/src/gfx10/opcodes.rs` is generated from Mesa's
`src/amd/compiler/aco_opcodes.py` (`mesa-22.3.0`, GFX10 column):

```text
Copyright (c) 2018 Valve Corporation

Permission is hereby granted, free of charge, to any person obtaining a
copy of this software and associated documentation files (the "Software"),
to deal in the Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, sublicense,
and/or sell copies of the Software, and to permit persons to whom the
Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice (including the next
paragraph) shall be included in all copies or substantial portions of the
Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL
THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS
IN THE SOFTWARE.
```

### 6. FFmpeg `wmapro` Decoder (`LGPL-2.1-or-later`)

The XMA2 frame decoder in `crates/larp-formats/src/xma.rs` follows FFmpeg's `wmaprodec.c`
(`LGPL-2.1-or-later`), incorporated under `GPL-3.0-or-later` pursuant to LGPL-2.1 §3.

### 7. `0x000NULL/vicehook` (`MIT`)

The x64 SEH native-call guard in `crates/larp-loader/src/guard.rs` follows
`0x000NULL/vicehook` (<https://github.com/0x000NULL/vicehook>), licensed under the MIT License:

```text
MIT License

Copyright (c) 2026 Ethan Aldrich

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

### 8. Rust Crates (`Cargo.toml` / `Cargo.lock`)

Direct and transitive Rust crate dependencies (including `mimalloc` [MIT], `iced-x86` [MIT],
`zlib-rs` [Zlib], `libdeflater` [Apache-2.0] / `libdeflate` [MIT], `opus-pure` [BSD-3-Clause],
`windows` / `windows-sys` [MIT OR Apache-2.0]) are resolved via Cargo under their respective
permissive open-source licenses.

---

## Format-Tables Exception

See [`ASSET-POLICY.md`](ASSET-POLICY.md) regarding `crates/larp-formats/src/bcpack-tables.bin`
(77,982 bytes), which contains the fixed entropy/dictionary constant tables required by the
BCPack block-compression format and is not covered by the repository's GPL-3.0 license.
