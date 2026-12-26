# `dirstat` Platform Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the `cwmoriarty/dirstat` monorepo containing the shared `dirstat-core` engine, shared `dirstat-server` and `web/` frontend (with DaisyDisk-style Radial Sunburst, Collector Tray, Cushion Treemap, and 4-tier dedupe), three branded products (`SynDirStat`, `LinDirStat`, `FinderStat` — native desktop windows + identical browser mode, no TUI), and the `https://dirstat.app` GitHub Pages landing site.

**Architecture:** One Cargo workspace (`crates/dirstat-core`, `crates/dirstat-server`, `crates/dirstat-desktop`, `apps/syndirstat`, `apps/lindirstat`, `apps/finderstat`) powers all three products. `FinderStat` (macOS `WKWebView`) and `LinDirStat` (Linux `WebKitGTK`) embed `dirstat-server` in-process on `127.0.0.1:0` with a random 256-bit per-launch token, while also supporting `--serve`/`--browser` mode identically to `SynDirStat`; all three serve the single embedded `web/dist` SPA parameterized at runtime via `GET /api/product`.

**Tech Stack:** Rust (Edition 2024, Tokio, Axum, Rusqlite WAL, Rayon, `tract-onnx`, `trash`, `tao`, `wry`, `rust-embed`), React + TypeScript + Vite + D3 + Dual HTML5 Canvas, GNU POSIX tar SPK packaging, macOS `.app`/`.dmg`, Linux `.deb`/`.AppImage`/`.tar.gz`, GitHub Pages (`site/CNAME` = `dirstat.app`).

**Spec:** [dirstat-platform-design.md](file:///Users/cwm/.gemini/antigravity/brain/0f751480-8eb1-4bcb-a120-c8ff82ed4ecb/dirstat-platform-design.md) (copied into `docs/superpowers/specs/2026-12-26-dirstat-platform-design.md` in Task 1).

## Global Constraints

- Base repo path: `/Users/cwm/Documents/dev/dirstat`, GitHub repo `https://github.com/cwmoriarty/dirstat`.
- Workspace version: `3.3.0` (`SPK_VERSION="3.3.0-0001"` so Synology DSM Package Center upgrades cleanly from `3.2.0-0001`).
- No TUI crate anywhere (`ratatui` / `crossterm` removed).
- Zero GPL Rust crates (`cargo deny check licenses` must pass).
- Brand-identical `web/` frontend using `milkweed.app` green palette (light `#2d6a4f`, dark `#74c69d`), vintage hardware instrument aesthetic, and plain short copy (zero buzzwords).
- Strict resource & safety invariants: idle RSS `< 25 MB`, active/ONNX RSS `< 150 MB`, `syn-dirstat-all-3.3.0.spk < 35 MB`, `dry_run = true` default, `O_NOFOLLOW` symlink guards, never modify `/Users/cwm/Documents/dev/cwmoriarty/README.md`.

## Review Focus

1. **Unauthenticated local-process / CSRF access in desktop mode**: When `dirstat-server` runs in desktop loopback mode with a `launch_token`, requests to mutating/data `/api/*` routes without either the `launch_token` query handshake or the resulting `HttpOnly; SameSite=Strict` cookie must return `401 Unauthorized` (pinned in Task 2).
2. **`POST /api/reveal` path-confinement & injection safety**: Revealing a path outside scanned/allowed roots, containing NUL bytes, or pointing to a symlink/missing file must return `400`/`403`/`404` and never execute `open -R` or `xdg-open` on untrusted targets (pinned in Task 2).
3. **Collector Tray remediation safety & Trash fallback**: Passing duplicate, overlapping (parent + child), root-volume, or symlinked paths into `POST /api/collector/remediate` must be rejected cleanly with zero filesystem mutation when `dry_run = true`, and must move valid files/folders into OS Trash (macOS/Linux) or `#recycle` (Synology) when confirmed (pinned in Tasks 1 & 2).
4. **Radial Sunburst edge cases (0-byte nodes, deep trees, tiny wedges)**: Computing polar partitions on empty directories, single-file roots, 0-byte trees, or 100k-file trees must never produce `NaN` angles/radii or freeze hover/zoom (pinned in Task 4).
5. **SynDirStat SPK continuity & no-TUI size budget**: `syn-dirstat-all-3.3.0.spk` must be valid GNU POSIX tar, `< 35 MB`, contain `syndirstat`, `ffmpeg`, `mobilenetv3.onnx`, and `INFO` version `3.3.0-0001` with zero TUI references (pinned in Task 5).

---

### Task 1: Monorepo Scaffold & `crates/dirstat-core` Extraction

**Files:**
- Create: `/Users/cwm/Documents/dev/dirstat/Cargo.toml`
- Create: `/Users/cwm/Documents/dev/dirstat/deny.toml`
- Create: `/Users/cwm/Documents/dev/dirstat/.gitignore`
- Create: `/Users/cwm/Documents/dev/dirstat/docs/superpowers/specs/2026-12-26-dirstat-platform-design.md`
- Create: `/Users/cwm/Documents/dev/dirstat/docs/superpowers/plans/2026-12-26-dirstat-platform-plan.md`
- Create: `/Users/cwm/Documents/dev/dirstat/crates/dirstat-core/Cargo.toml`
- Create: `/Users/cwm/Documents/dev/dirstat/crates/dirstat-core/src/lib.rs`
- Create: `/Users/cwm/Documents/dev/dirstat/crates/dirstat-core/src/product.rs`
- Migrate & adapt from `SynDirStat/crates/syndirstat-core/src/*` -> `crates/dirstat-core/src/*`:
  `archive.rs`, `bloat.rs`, `db.rs`, `dedupe.rs`, `diff.rs`, `governor.rs`, `image_dedupe.rs`, `io_sched.rs`, `models.rs`, `platform.rs`, `remediate.rs`, `scanner.rs`, `tree.rs`, `tree_json.rs`, `video_dedupe.rs`, `volumes.rs`

**Interfaces:**
- Produces:
  - `pub enum ProductKind { SynDirStat, LinDirStat, FinderStat }`
  - `pub struct ProductProfile { pub id: &'static str, pub name: &'static str, pub platform: &'static str, pub version: &'static str, pub trash_label: &'static str, pub can_reveal_in_os: bool, pub supports_desktop_window: bool, pub default_port: u16, pub bloat_categories: Vec<BloatCategorySpec> }`
  - `ProductKind::profile(self) -> ProductProfile`
  - `remediate::remediate_collector_paths(paths: &[PathBuf], action: CollectorAction, dry_run: bool, product: ProductKind, db: &Database, allowed_roots: &[PathBuf]) -> Result<CollectorOutcome, String>`
  - `bloat::classify_space_category(product: ProductKind, dir_name: &str, full_path: &Path) -> Option<BloatCategory>`
  - `platform::reveal_in_file_manager(product: ProductKind, path: &Path) -> io::Result<()>`

- [ ] **Step 1: Initialize `/Users/cwm/Documents/dev/dirstat` git repo and copy approved spec + plan into `docs/superpowers/`**
- [ ] **Step 2: Create workspace `Cargo.toml` (version `3.3.0`), `deny.toml` (allowing `MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`, `Unicode-3.0`, `MPL-2.0` if needed by `wry`/`trash` — verify exact licenses with `cargo deny`), and migrate `syndirstat-core` into `crates/dirstat-core`**
- [ ] **Step 3: Write failing tests in `crates/dirstat-core/src/product.rs` and `remediate.rs`**
  - `product_profiles_distinguish_syndirstat_lindirstat_and_finderstat` asserting distinct `id`, `name`, `trash_label`, `can_reveal_in_os`, and OS-specific `bloat_categories`.
  - `bloat_classifies_macos_linux_and_synology_categories` asserting `@eaDir`/`#snapshot` for SynDirStat, `.local/share/Trash`/`/var/cache` for LinDirStat, `.Trash`/`Library/Caches`/`DerivedData` for FinderStat.
  - `collector_remediation_rejects_overlaps_symlinks_roots_and_supports_dry_run_and_delete` covering Review Focus #3.
- [ ] **Step 4: Run `cargo test -p dirstat-core` to confirm failure, then implement `product.rs`, product-aware `bloat.rs`, `trash`-backed OS Trash support + `remediate_collector_paths` in `remediate.rs`, and `reveal_in_file_manager` in `platform.rs`**
- [ ] **Step 5: Run `cargo test -p dirstat-core && cargo test -p dirstat-core --no-default-features && cargo clippy -p dirstat-core --all-targets -- -D warnings && cargo deny check licenses`**
  - Expected: All 135+ unit tests PASS, 0 warnings, `licenses ok`.
- [ ] **Step 6: Commit** (`feat(core): initialize dirstat monorepo and extract dirstat-core with multi-OS profiles`)

---

### Task 2: Shared `crates/dirstat-server` (Product API, Reveal, Collector, Launch-Token Auth, Embedded Web)

**Files:**
- Create: `/Users/cwm/Documents/dev/dirstat/crates/dirstat-server/Cargo.toml`
- Create: `/Users/cwm/Documents/dev/dirstat/crates/dirstat-server/src/lib.rs`
- Migrate & adapt from `SynDirStat/crates/syndirstatd/src/*` -> `crates/dirstat-server/src/*`:
  `alerts.rs`, `auth.rs`, `media.rs`, `scheduler.rs`, `server.rs`, `watcher.rs`

**Interfaces:**
- Consumes: `dirstat_core::product::{ProductKind, ProductProfile}`, `dirstat_core::remediate::remediate_collector_paths`, `dirstat_core::platform::reveal_in_file_manager`
- Produces:
  - `pub struct ServerConfig { pub product: ProductKind, pub host: String, pub port: u16, pub data_dir: PathBuf, pub web_dir: Option<PathBuf>, pub launch_token: Option<String>, pub allow_unauth_localhost: bool }`
  - `pub struct BoundServer { pub addr: SocketAddr, pub shutdown_tx: oneshot::Sender<()>, pub handle: JoinHandle<Result<(), String>> }`
  - `pub async fn start_server(cfg: ServerConfig) -> Result<BoundServer, String>`
  - HTTP endpoints added on top of existing SynDirStat API:
    - `GET /api/product` -> JSON `ProductProfile`
    - `POST /api/reveal` (`{ "path": String }`) -> confines path to scanned/valid roots, rejects NUL/traversal/symlinks, invokes `reveal_in_file_manager`
    - `POST /api/collector/remediate` (`{ "paths": Vec<String>, "action": "trash" | "delete", "dry_run": bool }`) -> invokes `remediate_collector_paths`
    - `GET /?launch_token=<hex>` -> validates constant-time against `cfg.launch_token`, sets `HttpOnly; SameSite=Strict` desktop session cookie, redirects `302` to `/` (stripping token from URL).

- [ ] **Step 1: Write failing tests in `crates/dirstat-server/src/server.rs`**
  - `product_endpoint_returns_configured_brand_profile` asserting `GET /api/product` returns `finderstat` / `lindirstat` / `syndirstat`.
  - `desktop_launch_token_protects_api_and_exchanges_for_httponly_cookie` (Review Focus #1: unauthenticated `/api/volumes` returns `401`; valid `/?launch_token=...` returns `302` with `Set-Cookie: HttpOnly; SameSite=Strict` and subsequent `/api/volumes` returns `200`).
  - `reveal_endpoint_rejects_traversal_symlinks_and_out_of_scope_paths` (Review Focus #2).
  - `collector_remediate_endpoint_dry_run_and_live_validation` (Review Focus #3).
- [ ] **Step 2: Implement `crates/dirstat-server` with `start_server`, embedded `web/dist` (via `rust-embed` with `--web-dir` override and clean dev fallback), `launch_token` desktop auth middleware, `/api/product`, `/api/reveal`, and `/api/collector/remediate`**
- [ ] **Step 3: Run `cargo test -p dirstat-server && cargo clippy -p dirstat-server --all-targets -- -D warnings`**
  - Expected: All 45+ server tests PASS, 0 warnings.
- [ ] **Step 4: Commit** (`feat(server): add dirstat-server with product profile, launch-token auth, reveal, and collector API`)

---

### Task 3: `crates/dirstat-desktop` (`tao` + `wry`) & Three Branded App Crates (No TUI)

**Files:**
- Create: `/Users/cwm/Documents/dev/dirstat/crates/dirstat-desktop/Cargo.toml`
- Create: `/Users/cwm/Documents/dev/dirstat/crates/dirstat-desktop/src/lib.rs`
- Create: `/Users/cwm/Documents/dev/dirstat/apps/syndirstat/Cargo.toml` & `src/main.rs`
- Create: `/Users/cwm/Documents/dev/dirstat/apps/lindirstat/Cargo.toml` & `src/main.rs`
- Create: `/Users/cwm/Documents/dev/dirstat/apps/finderstat/Cargo.toml` & `src/main.rs`

**Interfaces:**
- Consumes: `dirstat_server::{ServerConfig, start_server}`, `dirstat_core::product::ProductKind`
- Produces:
  - `pub struct DesktopCli { pub serve: bool, pub browser: bool, pub host: String, pub port: u16, pub data_dir: Option<PathBuf>, pub web_dir: Option<PathBuf> }`
  - `pub fn run_app(product: ProductKind, cli: DesktopCli) -> Result<(), String>`
  - Binaries:
    - `syndirstat` (always browser/DSM server mode, default `--host 0.0.0.0 --port 8742`, supports `--reset-password`)
    - `lindirstat` (default: native `WebKitGTK` desktop window via `tao`+`wry` on `127.0.0.1:0` + launch token; `--serve` / `--browser`: browser server mode matching SynDirStat)
    - `finderstat` (default: native macOS `WKWebView` desktop window via `tao`+`wry` on `127.0.0.1:0` + launch token; `--serve` / `--browser`: browser server mode matching SynDirStat)

- [ ] **Step 1: Implement `crates/dirstat-desktop` with optional `desktop` Cargo feature (default enabled on `lindirstat` and `finderstat`; disabled on headless/musl builds)**
  - In desktop mode: spawns Tokio runtime thread running `start_server` on `127.0.0.1:0` with a CSPRNG 256-bit `launch_token`, opens a `1280×840` native window titled `FinderStat` / `LinDirStat` pointing to `http://127.0.0.1:{port}/?launch_token={token}`, handles clean server shutdown on window close.
  - In `--serve` or `--browser` mode: runs `start_server` directly on configured `--host`/`--port` (default `127.0.0.1:8742`), prints URL, and opens default browser when `--browser` is set.
- [ ] **Step 2: Implement `apps/syndirstat`, `apps/lindirstat`, `apps/finderstat` CLI entrypoints + unit tests for CLI flag parsing and default data directory resolution (`~/Library/Application Support/FinderStat`, `~/.local/share/lindirstat`, Synology `/var/packages/syn-dirstat/var`)**
- [ ] **Step 3: Run `cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings && cargo deny check licenses`**
  - Expected: All 3 app binaries build cleanly on macOS; `syndirstat` cross-compiles cleanly to `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` with `RUSTFLAGS="-D warnings"`.
- [ ] **Step 4: Commit** (`feat(apps): add dirstat-desktop (tao+wry) and syndirstat, lindirstat, finderstat binaries`)

---

### Task 4: Shared `web/` Frontend — Dynamic Brand Hydration, Radial Sunburst, and Collector Tray

**Files:**
- Migrate `SynDirStat/web/` -> `/Users/cwm/Documents/dev/dirstat/web/`
- Modify: `web/package.json` (version `3.3.0`), `web/src/types.ts`, `web/src/api/client.ts`, `web/src/App.tsx`, `web/src/components/Overview.tsx`, `web/src/components/TreemapView.tsx`, `web/src/components/DirectoryTree.tsx`, `web/src/components/FileList.tsx`, `web/src/index.css`
- Create: `web/src/components/SunburstView.tsx`
- Create: `web/src/components/sunburstLayout.ts` (pure polar partition + hit-testing logic for clean unit testing)
- Create: `web/src/components/CollectorTray.tsx`

**Interfaces:**
- Consumes: `GET /api/product`, `POST /api/reveal`, `POST /api/collector/remediate`
- Produces:
  - `computeSunburstArcs(root: FileNode, maxRings?: number, minAngleRad?: number): SunburstArc[]` (pure helper guaranteed never to emit `NaN` on 0-byte, empty, or deep trees — Review Focus #4)
  - `hitTestSunburstArc(arcs: SunburstArc[], dx: number, dy: number, innerR: number, outerR: number): SunburstArc | null`
  - `SunburstView` component: dual-canvas (`base` + `overlay`, 0 React rerenders on hover), interactive ring click-to-zoom, center hub click-to-zoom-out, synced right-hand ranked children list, and `+ Collect` / `Reveal` actions.
  - `CollectorTray` component: docked bar showing staged item count & total bytes, item removal, **Preview (Dry Run)** and **Move to Trash / `#recycle`** confirmation dialog.
  - Brand-identical header, document title, Space Radar labels, and Trash wording driven strictly from `ProductProfile` (`/api/product`).

- [ ] **Step 1: Add Vitest (or Node native test runner via `tsx`/pure TS unit tests) for `sunburstLayout.ts` covering Review Focus #4 (0-byte root, single file, 10-level deep tree, tiny sliver folding, polar hit-test accuracy)**
- [ ] **Step 2: Implement `sunburstLayout.ts`, `SunburstView.tsx`, `CollectorTray.tsx`, and wire dynamic `ProductProfile` hydration + `Sunburst` tab + `+ Collect` / `Reveal` buttons across `App.tsx`, `Overview.tsx`, `TreemapView.tsx`, `DirectoryTree.tsx`, and `FileList.tsx`**
- [ ] **Step 3: Run unit tests + `cd web && npm run build`**
  - Expected: All layout tests PASS, `tsc && vite build` succeeds with 0 errors.
- [ ] **Step 4: Commit** (`feat(web): add brand-agnostic product hydration, Radial Sunburst view, and Collector Tray`)

---

### Task 5: `dirstat.app` Landing Page, Multi-Platform Packaging & CI Workflows

**Files:**
- Create: `site/CNAME` (`dirstat.app`), `site/index.html`, `site/style.css`
- Create: `packaging/synology/*` (migrated from `SynDirStat/packaging/`, updated to `3.3.0-0001`, TUI removed from SPK!)
- Create: `packaging/macos/Info.plist`, `packaging/macos/package-macos.sh` (assembles `FinderStat.app` + `FinderStat-3.3.0-arm64.dmg` + bundled `mobilenetv3.onnx` + Homebrew cask snippet)
- Create: `packaging/linux/lindirstat.desktop`, `packaging/linux/package-linux.sh` (assembles `.deb`, `.tar.gz`, and `.AppImage` when `appimagetool` is present)
- Create: `scripts/build-synology.sh`, `scripts/package-synology.sh`, `scripts/update-cpan-repo.sh`, `scripts/fetch-onnx-model.sh`
- Create: `.github/workflows/ci.yml` (runs Rust tests/clippy/deny on Linux + macOS, builds SynDirStat SPKs + GHCR Docker image, builds LinDirStat Linux desktop `.deb`/`.tar.gz`/`.AppImage`, builds FinderStat macOS `.app`/`.dmg`, attaches all to GitHub Release on tags)
- Create: `.github/workflows/pages.yml` (deploys `site/` to GitHub Pages for `dirstat.app`)
- Create: `README.md` (clean, plain-language overview of `dirstat` platform + all 3 products)

- [ ] **Step 1: Build `site/` landing page for `dirstat.app` with vintage hardware instrument styling, `milkweed.app` green palette, plain short copy, and direct download cards for SynDirStat, LinDirStat, and FinderStat**
- [ ] **Step 2: Wire Synology SPK packaging (`3.3.0-0001`, no TUI, verify `syn-dirstat-all-3.3.0.spk < 35 MB` — Review Focus #5), macOS `FinderStat.app` + `.dmg` packaging, and Linux `LinDirStat` `.deb`/`.tar.gz` packaging**
- [ ] **Step 3: Write `.github/workflows/ci.yml` and `.github/workflows/pages.yml`**
- [ ] **Step 4: Run `./scripts/build-synology.sh && ./scripts/package-synology.sh && ./packaging/macos/package-macos.sh`**
  - Expected: All 3 SynDirStat SPKs (`all < 35 MB`, GNU POSIX tar) and `FinderStat.app` + `.dmg` assemble cleanly.
- [ ] **Step 5: Commit** (`feat(release): add dirstat.app landing page, multi-OS packaging, and CI workflows`)

---

### Task 6: Full Verification, Live E2E Across All 3 Brands, GitHub Repo & Pages Launch

**Files:**
- Verify: `/Users/cwm/Documents/dev/dirstat` (all builds, tests, packages)
- Update: `/Users/cwm/Documents/dev/cwmoriarty` (`cpan.zip` SPK sync — strictly preserving `cwmoriarty/README.md`!)

- [ ] **Step 1: Run full local verification suite**
  - `cargo fmt --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo clippy -p dirstat-core --no-default-features --all-targets -- -D warnings`
  - `cargo deny check licenses`
  - `cargo test --workspace`
  - `cargo test -p dirstat-core --no-default-features`
  - `cd web && npm run build`
- [ ] **Step 2: Run live E2E verification script booting `syndirstat`, `lindirstat --serve`, and `finderstat --serve`**
  - Verify distinct `/api/product` identities, scan + Sunburst/Treemap data, 4-tier dedupe + ONNX, Collector dry-run + live Trash/delete, `launch_token` 401/302/200 auth flow, idle RSS `< 25 MB`, post-ONNX RSS `< 150 MB`.
  - Smoke-test `FinderStat.app` binary launch on macOS.
- [ ] **Step 3: Create `cwmoriarty/dirstat` on GitHub, push `main` + tag `v3.3.0`, enable GitHub Pages (workflow deployment) with custom domain `dirstat.app`, publish `v3.3.0` GitHub Release with SynDirStat SPKs + FinderStat `.dmg`, sync `cwmoriarty/cwmoriarty` (`cpan.zip`, verifying `README.md` untouched), and watch GitHub Actions CI + Pages workflows pass green!**
