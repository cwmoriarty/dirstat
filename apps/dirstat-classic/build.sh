#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
CLASSIC_DIR="$ROOT_DIR/apps/dirstat-classic"
OUT_DIR="${1:-$ROOT_DIR/build/windows}"
mkdir -p "$OUT_DIR"

echo "==> Reading workspace version from Cargo.toml..."
VERSION="$(python3 - "$ROOT_DIR/Cargo.toml" <<'PY'
import re, sys
text = open(sys.argv[1], "r", encoding="utf-8").read()
m = re.search(r'(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"', text)
if not m:
    raise SystemExit("Failed to parse [workspace.package] version from Cargo.toml")
parts = m.group(1).strip().split(".")
while len(parts) < 4:
    parts.append("0")
print(".".join(parts[:4]))
PY
)"
echo "    Workspace version: $VERSION"

echo "==> Running host C99 unit tests for DirStat Classic layout, safety & formatting..."
zig cc -std=c99 -Wall -Wextra -Werror "$CLASSIC_DIR/tests/test_layout.c" -lm -o "$OUT_DIR/test_layout"
"$OUT_DIR/test_layout"
rm -f "$OUT_DIR/test_layout"

echo "==> Compiling Win32 XP-11 resource script (icon + manifest + VERSIONINFO, -DDIRSTAT_CLASSIC)..."
zig rc -DDIRSTAT_CLASSIC -- "$ROOT_DIR/packaging/windows/dirstat.rc" "$OUT_DIR/dirstat.res"

echo "==> Cross-compiling DirStat Classic (PE32 x86 i686, Windows XP SP3 subsystem 5.1, zero CRT)..."
zig cc -target x86-windows-gnu -std=c99 -Os -march=i686 -Wall -Wextra -Werror \
  -fno-builtin -fno-stack-protector \
  -c "$CLASSIC_DIR/src/win32_main.c" -o "$OUT_DIR/win32_main.o"

# Note: zig cc parses -Wl,--stack,<reserve> as a single integer (2 MiB reserve);
# we also set SizeOfStackCommit to 256 KiB (262144) in the PE32 Optional Header below.
zig cc -target x86-windows-gnu -s -nostdlib \
  -Wl,--subsystem,windows \
  -Wl,--entry,WinMainCRTStartup@0 \
  -Wl,--major-subsystem-version,5 -Wl,--minor-subsystem-version,1 \
  -Wl,--major-os-version,5 -Wl,--minor-os-version,1 \
  -Wl,--stack,2097152 \
  "$OUT_DIR/win32_main.o" "$OUT_DIR/dirstat.res" \
  -o "$OUT_DIR/dirstat-classic.exe" \
  -lkernel32 -luser32 -lgdi32 -lshell32 -lcomctl32 -lole32

rm -f "$OUT_DIR/win32_main.o" "$OUT_DIR/dirstat.res"

echo "==> Setting PE32 SizeOfStackCommit=256 KiB & verifying Windows XP SP3 compatibility + full ILT imports..."
python3 - "$OUT_DIR/dirstat-classic.exe" "$VERSION" <<'PY'
import struct, sys

path = sys.argv[1]
version_4 = sys.argv[2]
buf = bytearray(open(path, "rb").read())
pe_off = struct.unpack_from("<I", buf, 0x3C)[0]
assert buf[pe_off:pe_off+4] == b"PE\0\0", "invalid PE signature"
opt_off = pe_off + 24
magic = struct.unpack_from("<H", buf, opt_off)[0]
assert magic == 0x10B, f"expected PE32 (0x10b), got 0x{magic:x}"

# Set SizeOfStackReserve = 2 MiB (2097152) and SizeOfStackCommit = 256 KiB (262144),
# then write a valid PE32 Optional Header CheckSum (opt_off + 64).
struct.pack_into("<II", buf, opt_off + 72, 2097152, 262144)
struct.pack_into("<I", buf, opt_off + 64, 0)
checksum = 0
chk_off = opt_off + 64
padded = bytes(buf) + (b"\0" if len(buf) % 2 else b"")
for i in range(0, len(padded), 2):
    if i == chk_off or i == chk_off + 2:
        continue
    checksum += struct.unpack_from("<H", padded, i)[0]
    checksum = (checksum & 0xFFFF) + (checksum >> 16)
checksum = ((checksum & 0xFFFF) + (checksum >> 16) + len(buf)) & 0xFFFFFFFF
struct.pack_into("<I", buf, chk_off, checksum)
open(path, "wb").write(buf)

data = bytes(buf)
maj_os, min_os = struct.unpack_from("<HH", data, opt_off + 40)
maj_sub, min_sub = struct.unpack_from("<HH", data, opt_off + 48)
stack_reserve, stack_commit = struct.unpack_from("<II", data, opt_off + 72)

assert (maj_os, min_os) == (5, 1), f"expected OS 5.1, got {maj_os}.{min_os}"
assert (maj_sub, min_sub) == (5, 1), f"expected Subsystem 5.1, got {maj_sub}.{min_sub}"
assert stack_reserve == 2097152, f"expected stack reserve 2097152, got {stack_reserve}"
assert stack_commit == 262144, f"expected stack commit 262144, got {stack_commit}"

allowed_dlls = {
    "kernel32.dll", "user32.dll", "gdi32.dll", "shell32.dll",
    "comctl32.dll", "ole32.dll",
}

# Explicit Windows XP SP3 function allowlist per DLL (zero Vista+ or CRT symbols permitted)
xp_allowed_funcs = {
    "kernel32.dll": {
        "CloseHandle", "CreateFileW", "CreateThread", "ExitProcess",
        "FindClose", "FindFirstFileW", "FindNextFileW", "FreeLibrary",
        "GetCommandLineW", "GetCompressedFileSizeW", "GetDiskFreeSpaceExW",
        "GetDriveTypeW",
        "GetFileAttributesW", "GetFileInformationByHandle", "GetFullPathNameW",
        "GetLastError", "GetLogicalDriveStringsW", "GetModuleHandleW",
        "GetProcAddress", "GetProcessHeap", "GetTickCount", "GetVersion",
        "GetWindowsDirectoryW", "GlobalAlloc", "GlobalFree", "GlobalLock",
        "GlobalUnlock", "HeapAlloc", "HeapFree", "HeapReAlloc",
        "InterlockedExchange", "InterlockedIncrement",
        "LoadLibraryW", "LocalFree", "MulDiv", "QueryDosDeviceW",
        "SetErrorMode", "WaitForSingleObject",
    },
    "user32.dll": {
        "AppendMenuW", "BeginPaint", "ClientToScreen", "CloseClipboard",
        "CreatePopupMenu", "CreateWindowExW", "DefWindowProcW", "DestroyMenu",
        "DispatchMessageW", "DrawTextW", "EmptyClipboard", "EndPaint",
        "FillRect", "GetClientRect", "GetCursorPos", "GetDC", "GetFocus",
        "GetKeyState", "GetMessageW", "GetWindowLongW", "GetWindowTextLengthW",
        "GetWindowTextW", "InvalidateRect", "IsChild", "LoadCursorW",
        "LoadIconW", "LoadImageW", "MessageBoxW", "MoveWindow",
        "OpenClipboard", "PeekMessageW", "PostMessageW", "PostQuitMessage",
        "RegisterClassW", "ReleaseDC", "SendMessageW", "SetClipboardData",
        "SetFocus", "SetForegroundWindow", "SetWindowLongW", "SetWindowPos", "SetWindowTextW", "ShowWindow", "SystemParametersInfoW",
        "TrackPopupMenu", "TranslateMessage", "UpdateWindow", "wsprintfW",
    },
    "gdi32.dll": {
        "BitBlt", "CreateCompatibleBitmap", "CreateCompatibleDC",
        "CreateFontIndirectW", "CreateFontW", "CreatePen", "CreateSolidBrush",
        "DeleteDC", "DeleteObject", "Ellipse", "ExcludeClipRect",
        "GetDeviceCaps", "GetStockObject", "LineTo", "MoveToEx", "Polygon",
        "Rectangle", "SelectObject", "SetBkMode", "SetTextColor",
    },
    "shell32.dll": {
        "CommandLineToArgvW", "DragAcceptFiles", "DragFinish", "DragQueryFileW",
        "SHBrowseForFolderW", "SHFileOperationW", "SHGetPathFromIDListW",
        "ShellExecuteW",
    },
    "comctl32.dll": {
        "InitCommonControlsEx",
    },
    "ole32.dll": {
        "CoInitializeEx", "CoTaskMemFree", "CoUninitialize",
    },
}

num_rva = struct.unpack_from("<I", data, opt_off + 92)[0]
assert num_rva >= 3
imp_rva, imp_size = struct.unpack_from("<II", data, opt_off + 96 + 8)
rsrc_rva, rsrc_size = struct.unpack_from("<II", data, opt_off + 96 + 16)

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

imports_by_dll = {}
off = rva_to_off(imp_rva)
while True:
    orig_first, ts, fwd, name_rva, first_thunk = struct.unpack_from("<IIIII", data, off)
    if name_rva == 0:
        break
    noff = rva_to_off(name_rva)
    end = data.index(b"\0", noff)
    dll = data[noff:end].decode("ascii").lower()
    thunk_rva = orig_first if orig_first != 0 else first_thunk
    toff = rva_to_off(thunk_rva)
    funcs = []
    while True:
        entry = struct.unpack_from("<I", data, toff)[0]
        if entry == 0:
            break
        if entry & 0x80000000:
            funcs.append(f"ORDINAL#{entry & 0xFFFF}")
        else:
            hoff = rva_to_off(entry)
            fend = data.index(b"\0", hoff + 2)
            funcs.append(data[hoff + 2:fend].decode("ascii"))
        toff += 4
    imports_by_dll[dll] = sorted(funcs)
    off += 20

unexpected_dlls = [d for d in imports_by_dll if d not in allowed_dlls]
assert not unexpected_dlls, f"Non-XP DLL imports detected: {unexpected_dlls}"

for dll, funcs in sorted(imports_by_dll.items()):
    bad = [f for f in funcs if f not in xp_allowed_funcs[dll]]
    assert not bad, f"Unverified/non-XP imports in {dll}: {bad}"

# Verify resources: manifest + VERSIONINFO + 256x256 PNG icon payload in .rsrc
assert rsrc_rva != 0 and rsrc_size > 0, "Missing .rsrc section"
assert b"PerMonitorV2" in data and b"longPathAware" in data, "Manifest missing from .rsrc!"
assert version_4.encode("utf-16le") in data, f"VERSIONINFO {version_4} missing from .rsrc!"
assert "DirStat".encode("utf-16le") in data, "VERSIONINFO ProductName missing from .rsrc!"
assert "dirstat-classic.exe".encode("utf-16le") in data, "VERSIONINFO OriginalFilename dirstat-classic.exe missing from .rsrc!"
assert b"\x89PNG\r\n\x1a\n" in data, "256x256 PNG icon payload missing from .rsrc!"

total_funcs = sum(len(v) for v in imports_by_dll.values())
print(
    f"VERIFIED OK: {path} ({len(data):,} bytes) PE32 OS={maj_os}.{min_os} "
    f"Subsys={maj_sub}.{min_sub} Stack={stack_reserve // 1024}K/{stack_commit // 1024}K "
    f"CheckSum=0x{checksum:08x} ({len(imports_by_dll)} DLLs, {total_funcs} XP-verified functions)"
)
for dll, funcs in sorted(imports_by_dll.items()):
    print(f"  {dll} ({len(funcs)}): {', '.join(funcs)}")
PY
