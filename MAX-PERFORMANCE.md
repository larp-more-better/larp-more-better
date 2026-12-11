# Max Performance Setup (`v0.2.4`)

> **IMPORTANT — Will NOT work on its own:** Just like the original CNF `larp` source, this release does **not** bundle third-party runtime DLLs or game shaders. You need both **(1) runtime DLLs** (existing `Larp\bin\` folder or `.\fetch-runtime-deps.ps1`) **AND (2) your own `shader-replace\` folder** obtained separately (see [`ASSET-POLICY.md`](ASSET-POLICY.md)).

Three steps to reach steady maximum performance with `v0.2.4` — all verified performance defaults are baked ON inside `larp.exe`:

## 1. Pick Your Binary & Set Up Your Runtime Folder

- **`larp-v0.2.4-windows-znver5.zip`** — AMD Ryzen 9000 / Zen 5 (`-C target-cpu=znver5`).
- **`larp-v0.2.4-windows-x86_64-v3.zip`** — Intel Haswell+ / AMD Zen 1–4 (`x86-64-v3`).

**Existing `larp` folder:** Extract `larp.exe` directly into your existing `Larp\bin\` folder, keeping the exact filename **`larp.exe`** (NVIDIA driver profiles bind by executable name).

**Fresh setup:** Extract the zip into a folder and run the included official-publisher fetcher in PowerShell:

```powershell
.\fetch-runtime-deps.ps1              # Pass -SkipDlss on non-NVIDIA GPUs or -SkipFsr to skip FSR
```

`fetch-runtime-deps.ps1` downloads ONLY official publisher SDK binaries directly from their publishers (never any unofficial bundle or shaders):

- **Microsoft DirectX 12 Agility SDK `1.620.2`** (NuGet `Microsoft.Direct3D.D3D12`) -> `D3D12\`
- **SDL3 `3.4.22`** (`libsdl-org/SDL` GitHub Releases) -> `.\SDL3.dll`
- **AMD FidelityFX SDK `2.4.0`** (`GPUOpen-LibrariesAndSDKs/FidelityFX-SDK`, MIT) -> `fsr\`
- **NVIDIA DLSS `310.9.16`** (`NVIDIA/DLSS`) -> `dlss\`

Also install the official **Microsoft Visual C++ Redistributable (`x64`)** if not already present (<https://aka.ms/vs/17/release/vc_redist.x64.exe>), and place your own compiled **`shader-replace\`** folder beside `larp.exe` (or set `LARP_SHADER_REPLACE=<path>`).

## 2. Just Run `larp.exe` (Zero-Config Max Performance)

```powershell
.\larp.exe run
```

All four verified max-performance settings are **ON by default** — no environment variables are required:

| Setting | Default in `v0.2.4` | How to Override (if ever needed) |
|---|---|---|
| `W4-LOAD-VECTORIZE-ALIGN` | **ON** | `$env:LARP_OPT_ACTIVE = "W4-LOAD-VECTORIZE-ALIGN=0"` |
| `W9-PR2692` | **ON** | `$env:LARP_OPT_ACTIVE = "W9-PR2692=0"` |
| `LARP_W10_BG_TAME` | **ON** (`BgTame`) | `$env:LARP_W10_BG_TAME = "0"` (or `LARP_W10_CPU_SPIKE_FIX=1` for full spike-fix caps) |
| `LARP_DLSS_PRESET` | **`K`** | `$env:LARP_DLSS_PRESET = "M"` (or any letter `A`–`O` / numeric preset) |

- Experimental switches **`LARP_PLACEMENT=0`** and **`LARP_W10_ZERO_STALL=0`** remain **OFF by default**.
- **NVIDIA GPUs:** If prompted by the startup advisor, run `.\larp.exe nv-profile` once from an Administrator PowerShell/CMD inside `Larp\bin\` to bind the 2048 MiB driver shader-heap profile (`0x001ABC0F`) to `larp.exe`.

## 3. Pipeline Precompilation & Repeat Boots

- On first launch, `larp.exe` automatically translates and precompiles pipelines locally on your PC from your own game files into the per-adapter, per-driver disk cache.
- Optional dedicated precompile pass before playing:
  ```powershell
  $env:LARP_PRELOAD = "1"
  $env:LARP_PRELOAD_THREADS = "high"
  .\larp.exe run
  ```
- Repeat boots automatically load the hot drawn-pipeline set from disk and reach steady max FPS.
