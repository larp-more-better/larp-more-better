#!/usr/bin/env bash
set -euo pipefail

# Zero-game-asset & repository hygiene gate (see ASSET-POLICY.md).
# Usage:
#   bash scripts/check-policy.sh            # check repository tree
#   bash scripts/check-policy.sh --zip FILE # check packaged release zip

PY=""
for cand in python3 python; do
  if command -v "$cand" >/dev/null 2>&1 && "$cand" -c "import sys" >/dev/null 2>&1; then
    PY="$cand"
    break
  fi
done
: "${PY:?python3 or python is required}"

if [[ "${1:-}" == "--zip" ]]; then
  ZIP="${2:?missing zip path}"
  "$PY" - "$ZIP" << 'PY'
import sys, zipfile

zip_path = sys.argv[1]
forbidden_exts = (".hlsl", ".hlsli", ".views", ".interface", ".dxil", ".cso", ".dll", ".pdb", ".wpix")
required = {
    "larp.exe",
    "PLAY.bat",
    "play.ps1",
    "fetch-runtime-deps.ps1",
    "LICENSE",
    "THIRD-PARTY.md",
    "ASSET-POLICY.md",
    "MAX-PERFORMANCE.md",
    "README.txt",
}

with zipfile.ZipFile(zip_path) as zf:
    names = [info.filename for info in zf.infolist() if not info.is_dir()]

errors = []
for n in names:
    low = n.lower()
    if low.endswith(forbidden_exts):
        errors.append(f"forbidden file in archive: {n}")

present = set(names)
missing = sorted(required - present)
if missing:
    errors.append(f"missing required files: {', '.join(missing)}")

extra = sorted(present - required)
if extra:
    errors.append(f"unexpected extra files: {', '.join(extra)}")

if errors:
    for e in errors:
        print(f"POLICY FAIL ({zip_path}): {e}", file=sys.stderr)
    sys.exit(1)

print(f"POLICY OK ({zip_path}): {len(names)} files verified (0 shaders, 0 DLLs)")
PY
  exit 0
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

"$PY" - << 'PY'
import json
import os
import re
import sys
from pathlib import Path

root = Path(".")
errors = []

# List all non-.git, non-target files
files = []
for dirpath, dirnames, filenames in os.walk(root):
    dirnames[:] = [d for d in dirnames if d not in (".git", "target")]
    for fn in filenames:
        rel = (Path(dirpath) / fn).as_posix().removeprefix("./")
        files.append(rel)
files.sort()

# Explicit open-source allowlists documented in ASSET-POLICY.md and THIRD-PARTY.md
ALLOWED_OPEN_SOURCE_HLSL = {
    "crates/larp-gpu/src/nis/NIS_Main.hlsl",
    "crates/larp-gpu/src/mvfg.hlsl",
}
ALLOWED_EXCEPTION_BIN = {
    "crates/larp-formats/src/bcpack-tables.bin",
}
FORBIDDEN_BINARY_EXTS = (".dll", ".exe", ".pdb", ".wpix", ".zip", ".7z", ".msi", ".cab", ".dxil", ".cso")
SHADER_EXTS = (".hlsl", ".hlsli", ".views", ".interface")

for rel in files:
    p = Path(rel)
    low = rel.lower()

    # 1. Zero files under shaders/replace except README.md
    if rel.startswith("shaders/replace/") and rel != "shaders/replace/README.md":
        errors.append(f"game-derived file forbidden under shaders/replace/: {rel}")

    # 2. Zero shader files anywhere except allowlisted open-source shaders
    if low.endswith(SHADER_EXTS) and rel not in ALLOWED_OPEN_SOURCE_HLSL:
        errors.append(f"forbidden shader file outside allowlist: {rel}")

    # 3. Zero proprietary/compiled binaries
    if low.endswith(FORBIDDEN_BINARY_EXTS):
        errors.append(f"forbidden binary artifact in repo: {rel}")

    # 4. .bin policy: only disclosed bcpack-tables.bin and <=8 KiB synthetic unit-test fixtures
    if low.endswith(".bin"):
        if rel in ALLOWED_EXCEPTION_BIN:
            pass
        elif rel.startswith("crates/larp-shader/tests/") and p.stat().st_size <= 8192:
            pass
        else:
            errors.append(f"unallowlisted binary .bin file: {rel} ({p.stat().st_size} bytes)")

# 5. Surgical interoperability patch budget on by_hash/code.rs, defrag_scan.rs, fog_tile_bounds.rs
def strip_comments(text: str) -> str:
    return "\n".join(ln.split("//")[0] for ln in text.splitlines())

def hex_words(text: str) -> list[str]:
    return re.findall(r"0x[0-9a-fA-F_]+", strip_comments(text))

defrag_words = hex_words(Path("crates/larp-shader/src/emit/by_hash/defrag_scan.rs").read_text(encoding="utf-8"))
if len(defrag_words) > 128:
    errors.append(f"defrag_scan.rs exceeds original single-lane scan budget ({len(defrag_words)} > 128 words)")

fog_words = hex_words(Path("crates/larp-shader/src/emit/by_hash/fog_tile_bounds.rs").read_text(encoding="utf-8"))
if len(fog_words) > 8:
    errors.append(f"fog_tile_bounds.rs exceeds surgical guard budget ({len(fog_words)} > 8 words)")

code_nc = strip_comments(Path("crates/larp-shader/src/emit/by_hash/code.rs").read_text(encoding="utf-8"))
consts: dict[str, int] = {"DEFRAG_SCAN": len(defrag_words), 'include!("fog_tile_bounds.rs")': len(fog_words)}
for m in re.finditer(r"const\s+([A-Z0-9_]+):\s*&\[u32\]\s*=\s*&\[(.*?)\];", code_nc, re.S):
    n = len(re.findall(r"0x[0-9a-fA-F_]+", m.group(2)))
    if n > 16:
        errors.append(f"code.rs const {m.group(1)} exceeds surgical 16-word budget ({n} words)")
    consts[m.group(1)] = n

for idx, m in enumerate(re.finditer(r"Code\s*\{(.*?)\},", code_nc, re.S)):
    body = m.group(1)
    wm = re.search(r"words:\s*(&\[.*?\]|include!\([^)]+\)|[A-Z0-9_]+)", body, re.S)
    if not wm:
        errors.append(f"code.rs entry #{idx} has unparseable words expression")
        continue
    expr = wm.group(1).strip()
    if expr == "DEFRAG_SCAN":
        continue
    if expr.startswith("&["):
        n = len(re.findall(r"0x[0-9a-fA-F_]+", expr))
    else:
        n = consts.get(expr, 9999)
    if n > 16:
        errors.append(f"code.rs entry #{idx} exceeds surgical 16-word budget ({n} words)")

# 6. Check locales/*.json validity
for rel in files:
    if rel.startswith("locales/") and rel.endswith(".json"):
        try:
            json.loads(Path(rel).read_text(encoding="utf-8"))
        except Exception as exc:
            errors.append(f"invalid locale JSON {rel}: {exc}")

# 7. Scan text files for hardcoded local paths or private LAN/CGNAT IPs
path_ip_re = re.compile(r"(/home/[a-zA-Z0-9._-]+/|/Users/[a-zA-Z0-9._-]+/|192\.168\.[0-9]+\.[0-9]+|100\.64\.[0-9]+\.[0-9]+)")
for rel in files:
    if rel == "scripts/check-policy.sh" or rel.startswith("third-party/opus-1.5.2/"):
        continue
    p = Path(rel)
    if p.stat().st_size > 2 * 1024 * 1024:
        continue
    try:
        text = p.read_text(encoding="utf-8")
    except UnicodeDecodeError:
        continue
    for lineno, line in enumerate(text.splitlines(), 1):
        if rel == "apps/larp/src/ziplogs.rs" and "C:/Users/" in line:
            continue
        if path_ip_re.search(line):
            errors.append(f"hardcoded local path or private IP in {rel}:{lineno}")

if errors:
    for e in errors:
        print(f"POLICY FAIL: {e}", file=sys.stderr)
    sys.exit(1)

print(f"POLICY OK: {len(files)} files checked (0 shader replacements, 0 forbidden binaries, surgical code.rs verified, 0 path/IP leaks)")
PY
