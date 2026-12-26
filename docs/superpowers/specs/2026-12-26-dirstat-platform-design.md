# `dirstat` Platform Design — SynDirStat, LinDirStat, and FinderStat

## 1. Intent & Why

Extract SynDirStat's proven Rust storage-analysis and 4-tier deduplication engine into a single cross-platform monorepo (`cwmoriarty/dirstat`) that builds and ships **three brand-identical sibling products** with the exact same visual language, core engine, and feature set:

- **SynDirStat** — Synology DSM 7 NAS (`SPK` + multi-arch Docker, browser / DSM iframe mode)
- **LinDirStat** — Linux desktops and servers (native WebKitGTK desktop window `.AppImage` / `.deb` + browser `--serve` mode)
- **FinderStat** — macOS desktops and servers (native `WKWebView` `.app` / `.dmg` + browser `--serve` mode)

Plus a minimal static landing page at **`https://dirstat.app`** hosted via GitHub Pages directly from the monorepo.

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
- **One core engine (`dirstat-core`)**: 56-byte arena tree, parallel scanner with 16-way sharded hardlink accounting, SQLite WAL persistence, snapshot diffs, 4-tier dedupe (Exact, Perceptual Image + `MobileNetV3` ONNX, Video/Audio + 5-frame storyboards, Archive X-Ray), and safe journaled remediation.
- **One brand-identical frontend (`web/`)**: Vintage technical instrument aesthetic with `milkweed.app` green palette (`#2d6a4f` light / `#74c69d` dark), shared across all three tools with **zero frontend forks**.
- **Full DaisyDisk + WinDirStat visual toolkit in all three products**:
  - Interactive **Radial Sunburst** view (polar dual-canvas, 0-rerender hover, click-to-zoom rings, center hub zoom-out) alongside the existing **Cushion Treemap**.
  - **Collector Tray**: stage files/folders from Sunburst, Treemap, or Directory Tree into a bottom dock and run a single confirmed **Move to Trash / `#recycle`** or dry-run batch.
- **Native desktop windows + identical browser mode**: `LinDirStat` and `FinderStat` launch as native OS windows by default, and also accept `--serve` / `--browser` / `--host` / `--port` to run in browser mode exactly like `SynDirStat`.
- **Single-commit lockstep releases**: Every fix or feature lands once and ships cleanly to all three products.

### Non-Goals
- **No TUI**: Drop `syndirstat-tui` (`ratatui` / `crossterm`) across the monorepo.
- **No Windows port in v1**: Architecture keeps `PlatformOps` clean for future Windows support (`WinDirStat` / NTFS), without blocking macOS + Linux + Synology delivery.
- **No Electron / bundled Chromium**: Desktop windows use native OS WebViews (`WKWebView` on macOS, `WebKitGTK` on Linux) to preserve the `< 40 MB` memory and small-installer footprint.

### Anti-Goals (Failure Conditions)
- Divergent UI forks or feature drift between SynDirStat, LinDirStat, and FinderStat.
- Breaking existing SynDirStat DSM 7 SPK installs, `cpan.zip` Package Center metadata, or `< 40 MB` universal SPK size.
- Leaving an unauthenticated loopback API open to arbitrary local/browser callers in desktop mode.
- Introducing GPL Rust crates (must continue passing `cargo deny check licenses`).

## 3. Approaches Considered

### Repository Organization (User Selected: Option 1)
1. **Monorepo (`cwmoriarty/dirstat`) producing all 3 branded products + releases *(Selected)*** — Single repo holds `dirstat-core`, `dirstat-server`, `dirstat-desktop`, shared `web/`, three thin product entrypoints, and `site/` (`dirstat.app`). Zero cross-repo version-pinning churn.
2. **Core repo + 3 app repos** — Separate GitHub issue trackers/stars per product, but every shared change requires a 4-repo tag and pin dance.
3. **Hybrid monorepo + automated mirror repos** — Extra CI publishing glue up front; can be added later without changing the monorepo layout.

### Desktop Window Shell (User Selected: Option 1, no TUI, + browser mode)
1. **Native desktop window via pure-Rust `tao` + `wry` wrapping embedded `dirstat-server` *(Selected)*** — Uses Apple `WKWebView` (macOS) and `WebKitGTK` (Linux). Reuses 100% of the existing HTTP+SSE+Range `<video>`/`<img>` API with zero IPC rewrite, compiles via plain `cargo build`, MIT/Apache-2.0 licensed, and the exact same binary supports `--serve` browser mode.
2. **Full Tauri v2 IPC rewrite** — Duplicates 30+ HTTP endpoints into Tauri commands and loses native `<video>` HTTP 206 Range seeking / `EventSource` SSE streaming.
3. **Browser-only local daemon** — Simplest packaging, but lacks a native desktop app feel on macOS and Linux.

## 4. Architecture & Monorepo Layout

```text
dirstat/
├── Cargo.toml                     # Workspace root (dirstat-core, dirstat-server, dirstat-desktop, 3 apps)
├── deny.toml                      # Permissive-only license enforcement
├── crates/
│   ├── dirstat-core/              # Platform-agnostic scanner, arena tree, SQLite DB, 4-tier dedupe, remediation
│   │   └── src/
│   │       ├── platform/          # PlatformOps trait + linux.rs, macos.rs, synology.rs, mock.rs
│   │       ├── bloat.rs           # Product-aware Space Radar classifiers (DSM, Linux, macOS)
│   │       ├── volumes.rs         # Volume/mount discovery per OS
│   │       └── ...                # scanner, tree, tree_json, db, diff, dedupe, image_dedupe, video_dedupe, archive, remediate, io_sched, governor, models
│   ├── dirstat-server/            # Shared Axum HTTP + SSE + media Range server + auth + watcher + scheduler
│   └── dirstat-desktop/           # Thin tao + wry native WebView window launcher + OS "Reveal" & Trash bridge
├── apps/
│   ├── syndirstat/                # Binary: syndirstat (DSM 7 SPK + Docker; browser/DSM mode)
│   ├── lindirstat/                # Binary: lindirstat (Linux WebKitGTK window + --serve browser mode)
│   └── finderstat/                # Binary: finderstat (macOS WKWebView .app/.dmg + --serve browser mode)
├── web/                           # Single React + Vite + Canvas SPA shared by all 3 products
│   └── src/components/
│       ├── SunburstView.tsx       # NEW: DaisyDisk-style radial sunburst (dual-canvas, 0-rerender hover)
│       ├── CollectorTray.tsx      # NEW: Staged cleanup basket wired to journaled remediation
│       ├── TreemapView.tsx        # Vintage 2-axis parabolic cushion treemap (overlay spotlight)
│       ├── DuplicatesView.tsx     # 4-tier dedupe workbench
│       ├── ImageDiffLoupe.tsx     # Synchronized pan/zoom + pixel diff modal
│       ├── DualVideoReviewer.tsx  # Synced dual player + 5-frame clickable storyboards
│       └── ...                    # Overview, DirectoryTree, FileList, ExtensionsView, HistoryView, SettingsView
├── packaging/
│   ├── synology/                  # DSM 7 INFO.template, scripts, conf, icons, Dockerfile
│   ├── linux/                     # .desktop entry, icons, AppImage & .deb assembly scripts
│   └── macos/                     # Info.plist, .icns, FinderStat.app & .dmg assembly + Homebrew cask
├── site/                          # Landing page for https://dirstat.app (GitHub Pages + CNAME)
│   ├── CNAME                      # dirstat.app
│   ├── index.html
│   └── style.css
├── scripts/                       # Unified build, package, and release scripts
└── .github/workflows/
    ├── ci.yml                     # Tests, clippy, deny, Linux/macOS/Synology builds & release artifacts
    └── pages.yml                  # Auto-deploys site/ to GitHub Pages (dirstat.app)
```

## 5. Product Profile & OS Feature Matrix

A runtime `ProductProfile` exposed via `GET /api/product` configures the shared `web/` UI cleanly without any conditional builds:

| Capability | SynDirStat (Synology DSM 7) | LinDirStat (Linux) | FinderStat (macOS) |
| :--- | :--- | :--- | :--- |
| **Default Mode** | HTTP server (`:8742`, DSM iframe) | Native desktop window (`WebKitGTK`) | Native desktop window (`WKWebView`) |
| **Browser Mode** | Default (`--host`, `--port`) | `--serve` / `--browser` (`--host`, `--port`) | `--serve` / `--browser` (`--host`, `--port`) |
| **Safe Delete Target** | Synology `#recycle` | FreeDesktop Trash (`trash` crate) | macOS Finder Trash (`trash` crate) |
| **Extent / Clone Dedupe** | Linux `FIEMAP` + Btrfs `FICLONERANGE` | Linux `FIEMAP` + Btrfs/XFS `FICLONERANGE` | APFS `st_blocks` + safe `clonefile` dedupe (best-effort) |
| **Space / Bloat Radar** | `@synologydrive`, `#recycle`, `@eaDir`, `@docker`, `#snapshot` | Local Trash, `/var/cache`, Docker/Podman, Flatpak/Snap caches, `journald` | `~/.Trash`, `~/Library/Caches`, Xcode DerivedData, Time Machine snapshots, Homebrew/Docker caches |
| **OS File Reveal** | Copy path | `xdg-open` parent directory | `open -R <path>` ("Reveal in Finder") |
| **Visualizations** | Radial Sunburst + Cushion Treemap + Collector Tray | Radial Sunburst + Cushion Treemap + Collector Tray | Radial Sunburst + Cushion Treemap + Collector Tray |
| **4-Tier Dedupe + ONNX + FFmpeg** | Yes (bundled static FFmpeg + `mobilenetv3.onnx`) | Yes (system or bundled FFmpeg + `mobilenetv3.onnx`) | Yes (system or bundled FFmpeg + `mobilenetv3.onnx`) |
| **Distribution Artifacts** | `.spk` (`all`, `x86_64`, `arm64`) + `cpan.zip` + GHCR Docker | `.AppImage`, `.deb`, `.tar.gz` (x86_64 + arm64) | `FinderStat.app` + `.dmg` (arm64 + x86_64) + Homebrew Cask |

## 6. Key Engineering Calls (For Your Review)

These are builder calls made to keep the platform clean and fast — flag any you want changed:

1. **Loopback Auth Token for Desktop Windows**: When `FinderStat` or `LinDirStat` opens a native window, `dirstat-server` binds `127.0.0.1:0` with a random 256-bit launch token passed to the embedded WebView URL, immediately exchanged for an `HttpOnly; SameSite=Strict` session cookie and stripped from the URL. When launched with `--serve` on localhost, it prints the local URL (and opens the browser if `--browser` is passed); binding to non-loopback (`0.0.0.0`) retains password authentication.
2. **Embedded Web Assets**: Bundle `web/dist` directly into the `syndirstat`, `lindirstat`, and `finderstat` binaries (with `--web-dir` override for development), so each binary is self-contained with zero loose asset path issues.
3. **Existing `cwmoriarty/syndirstat` Compatibility**: Keep `cwmoriarty/cwmoriarty` (`cpan.zip`) and `ghcr.io/cwmoriarty/syndirstat` updated from `dirstat`'s SynDirStat build pipeline, and add a deprecation/migration note to `cwmoriarty/syndirstat` README without deleting past releases.
4. **No TUI Anywhere**: Remove `syndirstat-tui` completely (also shrinks `syn-dirstat-all-*.spk` from 37 MB down to ~31 MB).
5. **Cloudflare DNS for `dirstat.app`**: `dirstat.app` is not currently visible in the connected Cloudflare MCP account (`85337500289cf3c629f77a2779bf7cbe`). We will commit `site/CNAME` (`dirstat.app`) and `.github/workflows/pages.yml` in `cwmoriarty/dirstat`, enable GitHub Pages, and either apply DNS automatically once the zone is visible or provide the exact 4 GitHub Pages `A` records + `www` `CNAME` to paste into Cloudflare.

## 7. Verification Criteria

- `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo deny check licenses`, and `cargo test --workspace` all pass on macOS and Linux.
- All 3 products (`syndirstat`, `lindirstat`, `finderstat`) compile, boot in browser `--serve` mode, serve `/api/product` with their distinct brand profiles, and pass E2E API + Sunburst/Treemap/Collector/Dedupe checks.
- `FinderStat.app` launches natively on macOS with `WKWebView`, opens a real window with zero browser chrome, and supports Reveal in Finder + macOS Trash.
- `SynDirStat` SPKs (`all < 35 MB`, `x86_64`, `arm64`) assemble cleanly as GNU POSIX tar and pass verification.
- `site/` deploys cleanly to GitHub Pages with `CNAME = dirstat.app`.
