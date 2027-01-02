# Third-Party Software Notices & Trademark Disclaimers

`dirstat` (`DirStat`, `DirStat Classic`, `FinderStat`, `LinDirStat`, `SynDirStat`) is licensed under the MIT License (see `LICENSE`). All Rust crate dependencies are verified permissive (`MIT`, `Apache-2.0`, `Apache-2.0 WITH LLVM-exception`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `MPL-2.0`, `BSL-1.0`, `CC0-1.0`, `Zlib`, `Unicode-3.0`) on every build via `cargo deny check advisories licenses`.

## Bundled Components

### FFmpeg 7.1.1 — Synology SPK Packages & Docker Image Only (LGPL v2.1)
- **File**: `bin/ffmpeg` in Synology DSM `.spk` packages and `/usr/local/bin/ffmpeg` in the Synology Docker image (`ghcr.io/cwmoriarty/dirstat/syndirstat`), bundled as a standalone executable invoked via process spawn (not statically linked into Rust binaries)
- **License**: GNU Lesser General Public License v2.1 (LGPL-2.1-only)
- **Build configuration**: Decoder-only static build with `--disable-gpl --disable-nonfree --disable-version3` (exact reproducible script: `scripts/build-ffmpeg.sh`)
- **Corresponding source**: https://ffmpeg.org/releases/ffmpeg-7.1.1.tar.xz
- **Full license text**: https://www.gnu.org/licenses/old-licenses/lgpl-2.1.html
- **User relinking / replacement**: Because `ffmpeg` is executed as an external binary (`bin/ffmpeg` or `$PATH`), users may replace `ffmpeg` with any compatible FFmpeg build at any time.

Desktop builds (`FinderStat`, `LinDirStat`, `DirStat`, `DirStat Classic`) do not bundle FFmpeg or any neural network weights.

## Trademark Disclaimer

`dirstat`, `DirStat`, `DirStat Classic`, `FinderStat`, `LinDirStat`, and `SynDirStat` are independent open-source tools and are not affiliated with, sponsored by, or endorsed by Apple Inc., Microsoft Corporation, Synology Inc., The Linux Foundation, or Software Ambience Corp.
- macOS, Finder, APFS, and Apple Silicon are trademarks of Apple Inc.
- Windows, Windows XP, File Explorer, and NTFS are trademarks of Microsoft Corporation.
- Synology and DSM are trademarks of Synology Inc.
- Linux is the registered trademark of Linus Torvalds.
