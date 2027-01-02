# dirstat

Fast, read-only-by-default disk space visualizers and duplicate finders built on a shared Rust storage engine, plus a 67 KB zero-dependency Win32 Classic build for Windows XP through Windows 11.

**Website:** [dirstat.app](https://dirstat.app) (also via [dirstat.org](https://dirstat.org) and [lindirstat.com](https://lindirstat.com)) · **License:** MIT · **Telemetry:** None

---

## Tools & Downloads

All source code, issues, and CI live in this repository (`cwmoriarty/dirstat`). Release installers are published in dedicated per-tool repositories so every platform has clean, focused downloads.

| Tool | Platforms | UI & Engine | Deduplication | Packages & Releases |
| --- | --- | --- | --- | --- |
| **[DirStat](https://github.com/cwmoriarty/dirstat/releases/latest)** | Windows 10 – 11 (`x86_64`) | Native WebView2 window + `--browser` / `--serve` · Rust (`dirstat-scan`) | Exact (BLAKE3 / XXH3 / SHA-256) + Perceptual Images | Portable `.zip` (zero Registry writes, `--portable`) · [Releases](https://github.com/cwmoriarty/dirstat/releases/latest) |
| **[DirStat Classic](https://github.com/cwmoriarty/dirstat/releases/latest)** | Windows XP SP3 – 11 (`x86` / `x64`) | Native Win32 GDI Virtual ListView + Live Cushion Treemap · Pure C99, zero CRT (67 KB) | — (focused disk visualizer) | Single portable `.exe` (PE32 OS 5.1, HiDPI, `\\?\` long paths) · [Releases](https://github.com/cwmoriarty/dirstat/releases/latest) |
| **[FinderStat](https://github.com/cwmoriarty/finderstat/releases/latest)** | macOS 13+ (`arm64`) | Native WKWebView app + `--browser` / `--serve` · Rust `getattrlistbulk` | Exact + Perceptual Images | `.dmg` + Homebrew (`brew install --cask cwmoriarty/tap/finderstat`) · [Releases](https://github.com/cwmoriarty/finderstat/releases/latest) |
| **[LinDirStat](https://github.com/cwmoriarty/lindirstat/releases/latest)** | Linux (`x86_64`, `arm64`) | Native WebKitGTK window + `--browser` / `--serve` · Rust `getdents64` / Btrfs | Exact + Perceptual Images + Btrfs Reflink | `.deb` + `.tar.gz` · [Releases](https://github.com/cwmoriarty/lindirstat/releases/latest) |
| **[SynDirStat](https://github.com/cwmoriarty/syndirstat/releases/latest)** | Synology DSM 7 (`x86_64`, `arm64`) + Docker | Web UI (port `8742`) · Rust + LBA HDD sort + scheduled digests | Exact + Perceptual Images + Video (bundled LGPLv2.1 `ffmpeg`) + Btrfs Reflink | Universal `.spk` via [cpan.zip](https://cpan.zip) + GHCR Docker · [Releases](https://github.com/cwmoriarty/syndirstat/releases/latest) |

---

## Core Features

- **Radial Sunburst & Cushion Treemap**: Concentric radial sunburst rings with live center-hub telemetry and a zero-dependency squarified cushion treemap (`canvas` 2D, 0 idle GPU).
- **Accurate Disk Accounting**:
  - **Cloud placeholders never download**: Detects macOS `SF_DATALESS` (iCloud Drive / FileProvider) and Windows `RECALL_ON_DATA_ACCESS` / `OFFLINE` (OneDrive Files On-Demand), reporting `0 B` local allocation and skipping placeholders during duplicate hashing.
  - **Cloud-sync deletion warnings**: Flags staged files inside OneDrive, iCloud Drive, `CloudStorage`, Dropbox, and Google Drive before removal.
  - **Hardlinks, sparse files, and compression**: Tracks physical allocation (`st_blocks`, Windows `GetCompressedFileSizeW`), deduplicates shared inodes / NTFS `nFileIndex`, skips Windows reparse points and `subst` drives, and displays macOS APFS Purgeable space.
  - **Long paths**: Uses `\\?\` extended paths and `<longPathAware>true</longPathAware>` on Windows so paths over 260 characters scan cleanly.
- **Collector Cleanup Tray**: Stage files or folders across any view, run a dry-run preview, move safely to OS Trash / Recycle Bin / Synology `#recycle`, and update every chart immediately in memory without waiting for a rescan.
- **Folder-Scoped File Types**: Inspect extension shares across the full scan or scoped to the currently zoomed folder.
- **Low-Memory Million-File Views**: Depth-capped initial tree payloads with lazy `GET /api/tree?path=...` subtree hydration on drill-in.
- **Zero-Cloud Audit Reports**: Export standalone print-ready HTML/PDF reports, CSV, or JSON locally.

---

## Workspace Layout

```text
crates/
  dirstat-scan/       Core scanner, arena ScanTree, SQLite snapshots, OS volumes, Space Radar, Collector & Remediation
  dirstat-dedupe/     Exact BLAKE3/XXH3/SHA-256 + perceptual Image dedupe (+ optional `video-dedupe` for SynDirStat)
  dirstat-server/     Shared Axum HTTP/SSE backend, embedded Web UI, reqwest alerts, optional scheduler/watcher
  dirstat-desktop/    Shared native desktop shell (WebView window lifecycle, loopback launch token, --browser / --serve)
apps/
  dirstat-win/        DirStat for Windows 10–11 (WebView2 + --browser / --serve + --portable)
  dirstat-classic/    DirStat Classic for Windows XP SP3–11 (zero-CRT C99/Win32 GDI, 67 KB)
  finderstat/         FinderStat for macOS (WKWebView + --browser / --serve)
  lindirstat/         LinDirStat for Linux (WebKitGTK + --browser / --serve)
  syndirstat/         SynDirStat for Synology DSM 7 & Docker (enables video-dedupe + daemon scheduler/alerts/auth)
web/                  Shared React + TypeScript UI (zero D3, modular CSS)
site/                 Static landing page deployed to https://dirstat.app
packaging/            macOS (.dmg/Cask), Linux (.deb/.tar.gz), Windows (.zip/manifest), Synology (.spk/Dockerfile)
```

---

## Building from Source

```bash
# 1. Build and test the shared Web UI
cd web && npm ci && npm test && npm run build && cd ..

# 2. Run Rust format, clippy, unit tests, and license checks
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check advisories licenses

# 3. Build platform packages
./packaging/macos/package-macos.sh        # macOS FinderStat.dmg
./packaging/linux/package-linux.sh        # Linux .deb + .tar.gz
./apps/dirstat-classic/build.sh           # Windows XP–11 dirstat-classic.exe (requires Zig)
./scripts/build-synology.sh && ./scripts/package-synology.sh  # Synology DSM 7 .spk
```

On Windows 10/11 (PowerShell):
```powershell
.\packaging\windows\package-windows.ps1   # Windows 10–11 portable DirStat.zip
```

### Browser & Headless Modes

All desktop apps share the same CLI flags:
```bash
finderstat --browser                      # Open in your default browser
lindirstat --serve --host 127.0.0.1 --port 8742
dirstat.exe --portable                    # Keep data beside dirstat.exe
```

---

## Security & Legal

- Security policy and threat model: [SECURITY.md](SECURITY.md)
- Third-party license notices and trademark disclaimers: [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)
- License: [MIT](LICENSE)
