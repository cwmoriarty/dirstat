# dirstat

Unified Rust storage-analysis and multi-tier deduplication platform powering three platform-native tools from one shared codebase:

- **SynDirStat** (`apps/syndirstat`): Synology DSM 7 SPK package and multi-arch Docker image.
- **LinDirStat** (`apps/lindirstat`): Native Linux desktop app (`WebKitGTK`) plus `--serve` / `--browser` mode.
- **FinderStat** (`apps/finderstat`): Native macOS desktop app (`WKWebView`) plus `--serve` / `--browser` mode.

Landing page: [dirstat.app](https://dirstat.app)

## Workspace Layout

```text
crates/
  dirstat-core/     Shared scanner, 56-byte arena tree, SQLite WAL, snapshot diffs,
                    4-tier dedupe (Exact, Image + MobileNetV3 ONNX, Video/Audio, Archive X-Ray),
                    OS Space Radar, OS Trash & Collector remediation, OS reveal
  dirstat-server/   Shared Axum HTTP + SSE + media Range server, /api/product,
                    /api/reveal, /api/collector/remediate, desktop launch-token auth
  dirstat-desktop/  Pure-Rust tao + wry native WebView shell + --serve / --browser mode
apps/
  syndirstat/       Synology NAS server binary
  lindirstat/       Linux desktop & browser-mode binary
  finderstat/       macOS desktop & browser-mode binary
web/                Single shared React + Canvas frontend embedded in all three binaries
site/               Static landing page for dirstat.app (GitHub Pages)
packaging/          Synology SPK/Docker, macOS .app/.dmg, and Linux .deb/.tar.gz assets
```

## Features

- **Radial Sunburst & Cushion Treemap**: Explore directories in interactive concentric rings or 120fps cushion treemaps with hover overlays and path breadcrumbs.
- **Collector Cleanup Tray**: Stage files and folders across any view, run a dry-run check, and move them safely to macOS Trash, Linux FreeDesktop Trash, or Synology `#recycle`.
- **Four-Tier Deduplication**: Exact byte hashing (`BLAKE3`/`XXH3`/`SHA-256` with Linux FIEMAP LBA sorting), perceptual photo matching (`pHash` + bundled `MobileNetV3-Small` ONNX), video/audio fingerprinting with 5-frame storyboards, and Archive X-Ray.
- **OS Space Radar**: Highlights platform-specific storage bloat (Synology `@eaDir`/`#recycle`/`@synologydrive`, macOS `Caches`/`Xcode`/`MobileSync`, Linux `apt`/`journal`/containers).
- **Native Window & Browser Mode**: Desktop apps open a native OS WebView window secured with a per-launch 256-bit loopback token, or run as a local web server with `--serve` / `--browser`.

## Building from Source

```bash
# 1. Build shared frontend (embedded into all binaries at compile time)
cd web && npm ci && npm test && npm run build && cd ..

# 2. Run Rust tests & build all apps
cargo test --workspace
cargo build --release -p finderstat   # macOS
cargo build --release -p lindirstat   # Linux
cargo build --release -p syndirstat   # Synology / headless Linux
```

## Packaging

- **Synology DSM 7 SPKs**: `./scripts/build-synology.sh && ./scripts/package-synology.sh`
- **macOS `.app` & `.dmg`**: `./packaging/macos/package-macos.sh`
- **Linux `.deb` & `.tar.gz`**: `./packaging/linux/package-linux.sh`

## License

MIT. Bundled third-party components in Synology packages retain their respective licenses (`FFmpeg 7.1.1` LGPLv2.1 decoder-only, `MobileNetV3-Small` Apache-2.0).
