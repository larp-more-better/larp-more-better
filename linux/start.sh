#!/usr/bin/env bash
set -euo pipefail

fail() { printf 'LMB Linux: %s\n' "$*" >&2; exit 1; }
windows_path() { printf 'Z:%s\n' "${1//\//\\}"; }
absolute_path() { realpath -m -- "$1"; }

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
game_arg=${LMB_GAME_DIR:-}
game_exe=${LMB_GAME_EXE:-}
manual_proton=${LMB_PROTON:-${PROTONPATH:-}}
ge_version=${LMB_GE_VERSION:-}
install_root=${LMB_GE_INSTALL_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/Steam/compatibilitytools.d}
prefix=${LMB_PREFIX:-$HOME/.local/share/larp-more-better/pfx}
data=${LMB_DATA:-$HOME/.local/share/larp-more-better/data}
cache=${LMB_CACHE:-$HOME/.cache/larp-more-better}
config=${LMB_CONFIG:-$root/lmb.toml}
mfg_dll=${LMB_MFG_DLL:-$root/bin/mfg/MFGUnlocker.dll}
console=${LMB_CONSOLE:-series-s}
mfg=${LMB_MFG:-auto}
fg_multiplier=${LMB_FG_MULTIPLIER:-2x}
heap_prompt=${LMB_NV_HEAP_PROMPT:-0}
check=0
title_args=()
download_work=
trap 'if [[ -n ${download_work:-} && -d $download_work ]]; then rm -rf -- "$download_work"; fi' EXIT

usage() {
    cat <<'HELP'
Usage: ./linux/start.sh [options] GAME_DIRECTORY [-- GAME_ARGUMENTS...]

Options:
  --exe FILE             Executable name/path if the folder has several EXEs
  --proton DIR           Use this Proton installation without downloading GE
  --ge-version VERSION   Pin/download a GE release, for example 11-18
  --check                Validate and print the launch command without launching
  --no-mfg | --mfg       Disable or enable the optional MFG Unlocker
  --heap-prompt          Show the Windows-only NVIDIA heap prompt
  --allow-low-heap       Allow startup with a low NVIDIA shader heap
  -h, --help             Show this help

Without --proton or --ge-version, the launcher selects the latest GE-Proton
release. It downloads that release only if it is missing.
HELP
}

while (($#)); do
    case $1 in
        --exe)
            (($# >= 2)) || fail '--exe needs a file name or path.'
            game_exe=$2; shift 2 ;;
        --proton)
            (($# >= 2)) || fail '--proton needs a Proton directory.'
            manual_proton=$2; shift 2 ;;
        --ge-version)
            (($# >= 2)) || fail '--ge-version needs a version such as 11-18.'
            ge_version=$2; shift 2 ;;
        --check) check=1; shift ;;
        --no-mfg) mfg=0; shift ;;
        --mfg) mfg=1; shift ;;
        --allow-low-heap) export LARP_ALLOW_LOW_NV_HEAP=1; shift ;;
        --heap-prompt) heap_prompt=1; shift ;;
        -h|--help) usage; exit 0 ;;
        --)
            shift
            title_args=("$@")
            break ;;
        -* ) fail "Unknown option: $1. Use -- before game arguments." ;;
        *)
            if [[ -z $game_arg ]]; then
                game_arg=$1
                shift
            else
                fail "Unexpected argument: $1. Use -- before game arguments."
            fi ;;
    esac
done

[[ -n $game_arg ]] || { usage >&2; fail 'Provide a game directory.'; }
[[ $console == series-s || $console == series-x ]] || fail 'LMB_CONSOLE must be series-s or series-x.'
[[ $mfg == auto || $mfg == 0 || $mfg == 1 ]] || fail 'LMB_MFG must be auto, 0 or 1.'
[[ $fg_multiplier == 2x || $fg_multiplier == 3x || $fg_multiplier == 4x || $fg_multiplier == 5x || $fg_multiplier == 6x ]] || fail 'LMB_FG_MULTIPLIER must be 2x, 3x, 4x, 5x or 6x.'
[[ $heap_prompt == 0 || $heap_prompt == 1 ]] || fail 'LMB_NV_HEAP_PROMPT must be 0 or 1.'
[[ $(uname -m) == x86_64 ]] || fail 'An x86-64 Linux system is required.'

game_dir=$(absolute_path "$game_arg")
[[ -d $game_dir ]] || fail "Game directory not found: $game_dir"

resolve_game_exe() {
    local candidate name
    if [[ -n $game_exe ]]; then
        if [[ $game_exe == /* ]]; then candidate=$(absolute_path "$game_exe"); else candidate=$(absolute_path "$game_dir/$game_exe"); fi
        [[ -f $candidate ]] || fail "Game executable not found: $candidate"
        game_exe=$candidate
        return
    fi

    if [[ -f $game_dir/MicrosoftGame.config ]]; then
        name=$(python3 - "$game_dir/MicrosoftGame.config" <<'PY'
import sys
import xml.etree.ElementTree as ET

try:
    root = ET.parse(sys.argv[1]).getroot()
except (ET.ParseError, OSError):
    raise SystemExit(0)
for node in root.iter():
    if node.tag.rsplit('}', 1)[-1].lower() == 'executable':
        value = node.attrib.get('Name') or node.attrib.get('name') or (node.text or '').strip()
        if value:
            print(value.replace('\\', '/'))
            break
PY
)
        if [[ -n $name && -f $game_dir/$name ]]; then
            game_exe=$(absolute_path "$game_dir/$name")
            return
        fi
    fi

    local -a candidates=()
    while IFS= read -r -d '' candidate; do candidates+=("$candidate"); done \
        < <(find "$game_dir" -maxdepth 1 -type f -iname '*.exe' -print0 | sort -z)
    ((${#candidates[@]} == 1)) || {
        if ((${#candidates[@]} == 0)); then
            fail 'No executable was found. Pass --exe FILE or set LMB_GAME_EXE.'
        fi
        printf 'Executables found in the game folder\n' >&2
        printf '  %s\n' "${candidates[@]}" >&2
        fail 'Several executables were found. Choose one with --exe FILE.'
    }
    game_exe=${candidates[0]}
}
resolve_game_exe

normalise_ge_version() {
    local value=${1#GE-Proton}
    [[ $value =~ ^[0-9]+-[0-9]+([.-][A-Za-z0-9]+)*$ ]] || fail "Invalid GE-Proton version: $1"
    printf 'GE-Proton%s\n' "$value"
}

find_proton_dir() {
    local name=$1 dir
    local -a dirs=(
        "$install_root"
        "$HOME/.local/share/Steam/compatibilitytools.d"
        "$HOME/.steam/root/compatibilitytools.d"
        "$HOME/.steam/steam/compatibilitytools.d"
        "$HOME/.var/app/com.valvesoftware.Steam/data/Steam/compatibilitytools.d"
    )
    for dir in "${dirs[@]}"; do
        [[ -x $dir/$name/proton ]] && { printf '%s\n' "$dir/$name"; return 0; }
    done
    return 1
}

release_info() {
    local endpoint=$1
    curl -fsSL --retry 2 --connect-timeout 15 --max-time 60 "$endpoint" | python3 -c '
import json, sys
release = json.load(sys.stdin)
tag = release.get("tag_name", "")
assets = {asset.get("name"): asset.get("browser_download_url", "") for asset in release.get("assets", [])}
archive = f"{tag}-x86_64.tar.gz"
checksum = f"{tag}-x86_64.sha512sum"
if not tag.startswith("GE-Proton") or not assets.get(archive) or not assets.get(checksum):
    raise SystemExit("Release does not contain the expected x86_64 archive and SHA-512 file")
print(tag)
print(assets[archive])
print(assets[checksum])
'
}

download_ge_proton() {
    local tag=$1 archive_url=$2 checksum_url=$3 destination="$install_root/$1"
    local work archive checksum
    [[ -d $install_root ]] || mkdir -p -- "$install_root"
    if [[ -e $destination ]]; then
        [[ -x $destination/proton ]] || fail "Incomplete GE-Proton directory exists: $destination"
        printf '%s\n' "$destination"
        return
    fi

    work=$(mktemp -d -- "$install_root/.${tag}.download.XXXXXX") || fail 'Could not create a temporary Proton directory.'
    download_work=$work
    archive="$work/$tag-x86_64.tar.gz"
    checksum="$work/$tag-x86_64.sha512sum"
    printf 'Downloading %s from the official GE-Proton release…\n' "$tag" >&2
    if ! curl -fL --retry 3 --connect-timeout 20 --output "$archive" "$archive_url" ||
       ! curl -fsSL --retry 3 --connect-timeout 20 --output "$checksum" "$checksum_url" ||
       ! (cd -- "$work" && sha512sum --check --status "$tag-x86_64.sha512sum") ||
       ! tar -xzf "$archive" -C "$work"; then
        rm -rf -- "$work"
        fail "Could not download, verify or unpack $tag. No Proton installation was changed."
    fi
    [[ -x $work/$tag/proton ]] || { rm -rf -- "$work"; fail "The $tag archive did not contain an executable proton script."; }
    if ! mv -- "$work/$tag" "$destination"; then
        [[ -x $destination/proton ]] || fail "Could not install GE-Proton into $destination"
    fi
    rm -rf -- "$work"
    download_work=
    printf '%s\n' "$destination"
}

if [[ -n $manual_proton && -n $ge_version ]]; then
    fail 'Choose either --proton/LMB_PROTON/PROTONPATH or --ge-version, not both.'
fi
if [[ -n $manual_proton ]]; then
    proton=$(absolute_path "$manual_proton")
    [[ -x $proton/proton ]] || fail "Manual Proton directory has no executable proton script: $proton"
elif [[ -n $ge_version ]]; then
    tag=$(normalise_ge_version "$ge_version")
    proton=$(find_proton_dir "$tag") || {
        info=$(release_info "https://api.github.com/repos/GloriousEggroll/proton-ge-custom/releases/tags/$tag") || fail "Could not find official GE-Proton release $tag."
        mapfile -t release <<<"$info"
        [[ ${release[0]:-} == "$tag" ]] || fail "GitHub returned an unexpected release for $tag."
        if ((check)); then
            printf 'GE-Proton not installed. --check would download %s into %s\n' "$tag" "$install_root"
            proton="$install_root/$tag"
        else
            proton=$(download_ge_proton "$tag" "${release[1]}" "${release[2]}")
        fi
    }
else
    info=$(release_info 'https://api.github.com/repos/GloriousEggroll/proton-ge-custom/releases/latest') || fail 'Could not query the latest GE-Proton release.'
    mapfile -t release <<<"$info"
    tag=${release[0]:-}
    [[ -n $tag ]] || fail 'GitHub did not return a GE-Proton release tag.'
    proton=$(find_proton_dir "$tag") || {
        if ((check)); then
            printf 'Latest GE-Proton %s is not installed. --check would download it into %s\n' "$tag" "$install_root"
            proton="$install_root/$tag"
        else
            proton=$(download_ge_proton "$tag" "${release[1]}" "${release[2]}")
        fi
    }
fi

umu=$(type -P umu-run) || fail 'Install umu-launcher to provide umu-run.'
engine=$root/bin/larp.exe
if [[ -f $root/bin/larp-znver5.exe ]] &&
   grep -q '^vendor_id[[:space:]]*: AuthenticAMD' /proc/cpuinfo &&
   awk '/^cpu family/ { if ($NF >= 26) found=1; exit } END { exit !found }' /proc/cpuinfo; then
    cpu_flags=$(grep -m1 '^flags' /proc/cpuinfo || true)
    if [[ " $cpu_flags " == *" avx512f "* && " $cpu_flags " == *" avx512dq "* &&
          " $cpu_flags " == *" avx512bw "* && " $cpu_flags " == *" avx512vl "* ]]; then
        engine=$root/bin/larp-znver5.exe
    fi
fi
[[ -r $engine ]] || fail "Engine not found: $engine"
for file in "$root/bin/streamline/sl.interposer.dll" "$root/bin/streamline/sl.dlss_g.dll" \
            "$root/bin/dlss/nvngx_dlss.dll" "$root/bin/dlss/nvngx_dlssd.dll"; do
    if [[ ! -r $file ]]; then
        case $file in
            "$root/bin/dlss/nvngx_dlss.dll") [[ -r $root/bin/streamline/nvngx_dlss.dll ]] && continue ;;
        esac
        fail "Missing runtime file: $file"
    fi
done
if [[ $mfg == auto ]]; then
    if [[ -r $mfg_dll ]]; then mfg=1; else mfg=0; fi
fi
if [[ $mfg == 1 && ! -r $mfg_dll ]]; then fail "MFGUnlocker DLL not found: $mfg_dll"; fi
if [[ $mfg == 1 && ! -r $root/bin/mfg/MFGUnlocker.dll && ! -r $root/bin/mfg/winmm.dll && ! -r $root/bin/MFGUnlocker.dll ]]; then
    fail 'LarpMoreBetter also requires MFGUnlocker.dll or winmm.dll in bin/mfg for its capability check.'
fi

export GAMEID=${GAMEID:-umu-default}
export PROTONPATH=$proton WINEPREFIX=$(absolute_path "$prefix")
export PROTON_ENABLE_NVAPI=${PROTON_ENABLE_NVAPI:-1}
export PROTON_NVIDIA_NVCUDA=${PROTON_NVIDIA_NVCUDA:-1}
export DXVK_ENABLE_NVAPI=${DXVK_ENABLE_NVAPI:-1}
export LARP_AGILITY=${LARP_AGILITY:-0}
export LARP_GAME_DIR="$(windows_path "$game_dir")"
export LARP_DATA_DIR="$(windows_path "$(absolute_path "$data")")"
export LARP_CACHE_DIR="$(windows_path "$(absolute_path "$cache")")"
export LARP_LOG_FILE="$(windows_path "$(absolute_path "$cache")/last-run.log")"
export LARP_STREAMLINE_DIR="$(windows_path "$root/bin/streamline")"
export LARP_DLSS_PATH="$(windows_path "$root/bin/dlss")"
export LARP_FSR_PATH="$(windows_path "$root/bin/fsr")"
export LARP_XESS_PATH="$(windows_path "$root/bin/xess")"
export LARP_MFG_UNLOCKER=$mfg
if [[ $mfg == 1 ]]; then
    export LARP_MFG_UNLOCKER_DLL="$(windows_path "$(absolute_path "$mfg_dll")")"
    export LARP_FG_BACKEND=streamline
    export LARP_FRAME_GENERATOR=dlss LARP_FRAME_GENERATION=$fg_multiplier LARP_FRAME_WARP=0
else
    unset LARP_MFG_UNLOCKER_DLL
fi
if [[ $heap_prompt == 0 ]]; then export LARP_SKIP_NV_PROFILE_PROMPT=1; else unset LARP_SKIP_NV_PROFILE_PROMPT LARP_ALLOW_LOW_NV_HEAP; fi
gpu=${LMB_GPU:-}
if [[ -n $gpu ]]; then export VKD3D_FILTER_DEVICE_NAME=$gpu; else unset VKD3D_FILTER_DEVICE_NAME; fi
for path in "$root" "$game_dir" "$(absolute_path "$prefix")" "$(absolute_path "$data")" "$(absolute_path "$cache")" "$(dirname -- "$(absolute_path "$config")")" "$(dirname -- "$(absolute_path "$mfg_dll")")"; do
    case $path in /home/*|/usr/*|/tmp/*) continue ;; esac
    export PRESSURE_VESSEL_FILESYSTEMS_RW="${PRESSURE_VESSEL_FILESYSTEMS_RW:+$PRESSURE_VESSEL_FILESYSTEMS_RW:}$path"
done

cmd=("$umu" "$(windows_path "$engine")" run "$(windows_path "$game_exe")"
     --execute --console "$console" --config "$(windows_path "$(absolute_path "$config")")" -- "${title_args[@]}")
printf 'Engine: %s\nProton: %s\nGame directory: %s\nExecutable: %s\nConsole: %s\nMFGUnlocker: %s\nData: %s\nCache: %s\nLog: %s\n' \
    "$engine" "$proton" "$game_dir" "$game_exe" "$console" "$mfg" "$(absolute_path "$data")" "$(absolute_path "$cache")" "$(absolute_path "$cache")/last-run.log"
if ((check)); then
    printf 'Command: '; printf '%q ' "${cmd[@]}"; printf '\n'
    exit 0
fi
if [[ $heap_prompt == 0 ]]; then printf 'Note: Windows shader heap prompt skipped under Proton; the Linux driver was not changed.\n' >&2; fi
mkdir -p -- "$(absolute_path "$prefix")" "$(absolute_path "$data")" "$(absolute_path "$cache")"
cd -- "$root"
exec "${cmd[@]}"
