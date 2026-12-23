# Running LarpMoreBetter on Linux

`start.sh` launches the Windows build of LarpMoreBetter through UMU and GE-Proton. Pass the game directory. The script reads the executable from `MicrosoftGame.config`, or lets you select one with `--exe` if detection is ambiguous.

## Requirements

- 64-bit Linux with an NVIDIA driver or another Vulkan driver compatible with the game.
- `umu-run` from the `umu-launcher` package.
- `curl`, `python3`, `tar`, `sha512sum`, and `realpath`.
- A complete, legally obtained game directory, usually containing `MicrosoftGame.config` and the game archives.
- The separately supplied LarpMoreBetter files in `bin/`, including `bin/larp.exe`, Streamline, and the DLSS DLLs. This source repository does not include game files or Windows runtime binaries.

Place the script in the LarpMoreBetter package beside `bin/` and `lmb.toml`. The repository clone does not contain the runtime files. Prepare a package directory from the source and add `bin/` and the configuration from your lawful copy of LarpMoreBetter. You do not need to copy any files from the game directory into the repository.

If GE-Proton is not installed, the script downloads the latest x86_64 release from the official GE-Proton GitHub repository, verifies its SHA-512 checksum, and installs it to `~/.local/share/Steam/compatibilitytools.d/`. The archive is large, around 600 MB.

## Launching

From the root of the clone or extracted package, run:

```bash
chmod +x linux/start.sh
./linux/start.sh "$HOME/Games/MyGame"
```

Quote the path if it contains spaces. Put additional game arguments after `--`:

```bash
./linux/start.sh "$HOME/Games/MyGame" -- -windowed
```

If the directory contains multiple `.exe` files, select the main executable:

```bash
./linux/start.sh --exe Game.exe "$HOME/Games/MyGame"
```

`--exe` also accepts a path relative to the game directory. You can set `LMB_GAME_EXE` in the environment. Use `--check` to validate the configuration and print the launch command.

## Choosing GE-Proton

By default, the script checks the latest published x86_64 GE-Proton release. If it is already installed in a known `compatibilitytools.d` directory, no download is needed. The latest release found while preparing this guide is **[GE-Proton11-19](https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton11-19)**.

To pin a specific release and download it if it is missing:

```bash
./linux/start.sh --ge-version 11-18 "$HOME/Games/MyGame"
```

You can also put the version option after the game directory:

```bash
./linux/start.sh "$HOME/Games/MyGame" --ge-version 11-18
```

The full name `GE-Proton11-18` is also accepted. A later launch without `--ge-version` selects the latest release again.

You can pass the directory of an already installed Proton version manually. In this mode, the script does not download GE-Proton:

```bash
./linux/start.sh --proton "$HOME/.local/share/Steam/compatibilitytools.d/GE-Proton11-18" "$HOME/Games/MyGame"
```

Use `LMB_PROTON` or `PROTONPATH` for manual selection. `--proton` or either of these variables conflicts with `--ge-version` or `LMB_GE_VERSION`, so use only one selection method.

### Note about 11-18

The maintainer of this fork reports that, in their tests with this LarpMoreBetter build, GE-Proton11-18 worked better than GE-Proton11-19. For that reason, the launcher can pin and download 11-18 even though the GE author marked [11-18 as buggy](https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton11-18), citing missing patches for `lsteamclient`, the UMU/Steam helpers, and the Wayland overlay. In [11-19](https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton11-19), the author announced that these fixes were restored. This comparison is based on the fork maintainer's tests and has not been independently reproduced for this change.

## Environment variables

| Variable | Purpose | Default |
| --- | --- | --- |
| `LMB_GAME_DIR` | Game directory when no positional argument is provided | unset |
| `LMB_GAME_EXE` | Executable when automatic detection is ambiguous | From `MicrosoftGame.config` or the only `.exe` |
| `LMB_PROTON` / `PROTONPATH` | Manual Proton directory | Automatic GE-Proton |
| `LMB_GE_VERSION` | Pinned GE version, for example `11-18` | Latest release |
| `LMB_GE_INSTALL_DIR` | Install directory for automatically downloaded GE releases | `~/.local/share/Steam/compatibilitytools.d` |
| `LMB_PREFIX` | Wine prefix | `~/.local/share/larp-more-better/pfx` |
| `LMB_DATA` | LarpMoreBetter data | `~/.local/share/larp-more-better/data` |
| `LMB_CACHE` | Cache and latest log | `~/.cache/larp-more-better` |
| `LMB_CONFIG` | LarpMoreBetter configuration | `lmb.toml` in the package root |
| `LMB_CONSOLE` | `series-s` or `series-x` profile | `series-s` |
| `LMB_GPU` | Optional Vulkan device name filter | Unset, allowing the driver to select a device |
| `LMB_MFG` | Automatically enable, disable with `0`, or enable with `1` the MFG Unlocker | `auto` |
| `LMB_MFG_DLL` | MFG Unlocker DLL path | `bin/mfg/MFGUnlocker.dll` |
| `LMB_FG_MULTIPLIER` | Frame generation multiplier from `2x` to `6x` | `2x` |
| `LMB_NV_HEAP_PROMPT` | Show the Windows-only NVIDIA memory dialog | `0` |
| `PROTON_ENABLE_NVAPI` | Enable NVAPI in Proton | `1` |
| `PROTON_NVIDIA_NVCUDA` | Enable NVIDIA CUDA support in Proton | `1` |
| `DXVK_ENABLE_NVAPI` | Enable NVAPI support in DXVK | `1` |
| `LARP_XESS_PATH` | XeSS runtime folder | `bin/xess` |
| `LARP_AGILITY` | Use the bundled Agility SDK when set to a nonzero value | `0` under Proton |

The device filter is unset by default so systems with other NVIDIA cards, AMD GPUs, or integrated graphics are not hidden by a model-specific filter. Set `LMB_GPU` only when you need to choose a particular Vulkan device.

`LARP_AGILITY=0` selects the system D3D12 runtime for the stock v0.8.1 package under Proton. The default may change when [PR #692](https://github.com/larp-more-better/larp-more-better/pull/692) is merged. Until [PR #467](https://github.com/larp-more-better/larp-more-better/pull/467) is merged, this script also skips the Windows-only NVIDIA heap prompt by default. `--heap-prompt` opts back into that prompt, while `--allow-low-heap` allows startup with a low NVIDIA shader heap.

## Files and logs

By default, the prefix is stored in `~/.local/share/larp-more-better/pfx`, data in `~/.local/share/larp-more-better/data`, and the cache and latest log in `~/.cache/larp-more-better/last-run.log`. Use the variables in the table to move these directories.

The script only passes the game, installation, and data directories to Proton and UMU. It does not change Steam settings for other games.
