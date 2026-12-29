#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
CLASSIC_DIR="$ROOT_DIR/apps/dirstat-classic"
OUT_DIR="${1:-$ROOT_DIR/build/windows}"
mkdir -p "$OUT_DIR"

echo "==> Running host C99 unit tests for DirStat Classic layout & formatting..."
zig cc -std=c99 -Wall -Wextra -Werror "$CLASSIC_DIR/tests/test_layout.c" -lm -o "$OUT_DIR/test_layout"
"$OUT_DIR/test_layout"
rm -f "$OUT_DIR/test_layout"

echo "==> Compiling Win32 XP-11 resource manifest..."
zig rc -- "$ROOT_DIR/packaging/windows/dirstat.rc" "$OUT_DIR/dirstat.res"

echo "==> Cross-compiling DirStat Classic (PE32 x86, Windows XP SP3 subsystem 5.1, zero CRT)..."
zig cc -target x86-windows-gnu -std=c99 -Os -Wall -Wextra \
  -fno-builtin -fno-stack-protector -mno-stack-arg-probe \
  -c "$CLASSIC_DIR/src/win32_main.c" -o "$OUT_DIR/win32_main.o"

zig cc -target x86-windows-gnu -s -nostdlib \
  -Wl,--subsystem,windows \
  -Wl,--entry,WinMainCRTStartup@0 \
  -Wl,--major-subsystem-version,5 -Wl,--minor-subsystem-version,1 \
  -Wl,--major-os-version,5 -Wl,--minor-os-version,1 \
  "$OUT_DIR/win32_main.o" "$OUT_DIR/dirstat.res" \
  -o "$OUT_DIR/dirstat-classic.exe" \
  -lkernel32 -luser32 -lgdi32 -lshell32 -lcomctl32 -lshlwapi -lole32

rm -f "$OUT_DIR/win32_main.o" "$OUT_DIR/dirstat.res"

echo "==> Verifying PE32 Windows XP SP3 binary compatibility..."
python3 - "$OUT_DIR/dirstat-classic.exe" <<'PY'
import re, struct, sys

path = sys.argv[1]
data = open(path, "rb").read()
pe_off = struct.unpack_from("<I", data, 0x3C)[0]
assert data[pe_off:pe_off+4] == b"PE\0\0", "invalid PE signature"
opt_off = pe_off + 24
magic = struct.unpack_from("<H", data, opt_off)[0]
maj_os, min_os = struct.unpack_from("<HH", data, opt_off + 40)
maj_sub, min_sub = struct.unpack_from("<HH", data, opt_off + 48)
assert magic == 0x10B, f"expected PE32 (0x10b), got 0x{magic:x}"
assert (maj_os, min_os) == (5, 1), f"expected OS 5.1, got {maj_os}.{min_os}"
assert (maj_sub, min_sub) == (5, 1), f"expected Subsystem 5.1, got {maj_sub}.{min_sub}"

allowed_dlls = {
    "kernel32.dll", "user32.dll", "gdi32.dll", "shell32.dll",
    "comctl32.dll", "shlwapi.dll", "ole32.dll",
}
# Inspect the actual PE Import Directory table (not strings like dynamically loaded dwmapi.dll)
num_rva = struct.unpack_from("<I", data, opt_off + 92)[0]
assert num_rva >= 2
imp_rva, imp_size = struct.unpack_from("<II", data, opt_off + 96 + 8)
num_sections = struct.unpack_from("<H", data, pe_off + 6)[0]
opt_size = struct.unpack_from("<H", data, pe_off + 20)[0]
sec_off = opt_off + opt_size
sections = []
for i in range(num_sections):
    s = sec_off + i * 40
    vsize, vrva, rsize, rptr = struct.unpack_from("<IIII", data, s + 8)
    sections.append((vrva, vsize, rptr, rsize))

def rva_to_off(rva):
    for vrva, vsize, rptr, rsize in sections:
        if vrva <= rva < vrva + max(vsize, rsize):
            return rptr + (rva - vrva)
    raise ValueError(f"RVA 0x{rva:x} not mapped")

imported = []
off = rva_to_off(imp_rva)
while True:
    orig_first, ts, fwd, name_rva, first_thunk = struct.unpack_from("<IIIII", data, off)
    if name_rva == 0:
        break
    noff = rva_to_off(name_rva)
    end = data.index(b"\0", noff)
    dll = data[noff:end].decode("ascii").lower()
    imported.append(dll)
    off += 20

unexpected = [d for d in imported if d not in allowed_dlls]
assert not unexpected, f"Non-XP DLL imports detected: {unexpected}"
assert b"PerMonitorV2" in data and b"longPathAware" in data, "Manifest missing from .rsrc!"
print(f"VERIFIED OK: {path} ({len(data):,} bytes) PE32 OS={maj_os}.{min_os} Subsys={maj_sub}.{min_sub} DLLs={sorted(imported)}")
PY
