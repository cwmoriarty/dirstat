#!/usr/bin/env bash
set -euo pipefail

# Generate Synology Package Center index and landing page for cpan.zip (cwmoriarty/cwmoriarty).
# IMPORTANT: Never touches README.md in the destination repository.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
DEST_ROOT="${1:-${ROOT_DIR}/../cwmoriarty}"
SRC_PACKAGES="${ROOT_DIR}/packages/syndirstat"
PACKAGES_DIR="${DEST_ROOT}/packages/syndirstat"
REPO_DIR="${DEST_ROOT}/repository"

VERSION="$(grep -m1 '^version = ' "${ROOT_DIR}/Cargo.toml" | cut -d'"' -f2 || true)"
if [ -z "${VERSION}" ]; then
    echo "ERROR: Could not determine version from Cargo.toml." >&2
    exit 1
fi
SPK_VERSION="${VERSION}-0001"
BASE_URL="https://cpan.zip"
RELEASE_BASE="https://github.com/cwmoriarty/syndirstat/releases/download/v${VERSION}"

mkdir -p "${PACKAGES_DIR}" "${REPO_DIR}"
rm -f "${PACKAGES_DIR}"/syn-dirstat-*.spk
cp "${SRC_PACKAGES}"/syn-dirstat-*-"${VERSION}".spk "${PACKAGES_DIR}/"
cp "${ROOT_DIR}/packaging/synology/PACKAGE_ICON.PNG" "${PACKAGES_DIR}/icon_72.png"
cp "${ROOT_DIR}/packaging/synology/PACKAGE_ICON_256.PNG" "${PACKAGES_DIR}/icon_256.png"

get_md5() {
    if command -v md5sum >/dev/null 2>&1; then
        md5sum "$1" | awk '{print $1}'
    else
        md5 -q "$1"
    fi
}

get_sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

X86_SPK="${PACKAGES_DIR}/syn-dirstat-x86_64-${VERSION}.spk"
ARM_SPK="${PACKAGES_DIR}/syn-dirstat-arm64-${VERSION}.spk"
ALL_SPK="${PACKAGES_DIR}/syn-dirstat-all-${VERSION}.spk"

ALL_MD5=$(get_md5 "${ALL_SPK}")
ALL_SHA256=$(get_sha256 "${ALL_SPK}")

X86_SIZE=$(stat -f%z "${X86_SPK}" 2>/dev/null || stat -c%s "${X86_SPK}")
ARM_SIZE=$(stat -f%z "${ARM_SPK}" 2>/dev/null || stat -c%s "${ARM_SPK}")
ALL_SIZE=$(stat -f%z "${ALL_SPK}" 2>/dev/null || stat -c%s "${ALL_SPK}")

fmt_mb() { awk "BEGIN {printf \"%.1f MB\", $1/1048576}"; }
X86_HR=$(fmt_mb "${X86_SIZE}")
ARM_HR=$(fmt_mb "${ARM_SIZE}")
ALL_HR=$(fmt_mb "${ALL_SIZE}")

cat <<EOF > "${REPO_DIR}/packages.json"
{
  "packages": [
    {
      "package": "syn-dirstat",
      "version": "${SPK_VERSION}",
      "dname": "SynDirStat",
      "name": "SynDirStat",
      "desc": "Storage visualizer and duplicate finder for Synology DSM 7. Provides Radial Sunburst and cushion treemaps, Collector Tray cleanup, DSM Bloat Radar, LBA-sorted exact, perceptual Image, and Video (5-frame storyboards) deduplication, scheduled dedupe digests, bundled LGPLv2.1 ffmpeg, and Btrfs reflink or #recycle remediation.",
      "link": "${BASE_URL}/packages/syndirstat/syn-dirstat-all-${VERSION}.spk",
      "fallback_link": "${RELEASE_BASE}/syn-dirstat-all-${VERSION}.spk",
      "md5": "${ALL_MD5}",
      "sha256": "${ALL_SHA256}",
      "size": ${ALL_SIZE},
      "icon": "${BASE_URL}/packages/syndirstat/icon_256.png",
      "thumbnail": [
        "${BASE_URL}/packages/syndirstat/icon_72.png",
        "${BASE_URL}/packages/syndirstat/icon_256.png"
      ],
      "thumbnail_retina": [
        "${BASE_URL}/packages/syndirstat/icon_256.png"
      ],
      "qinst": true,
      "qupgrade": true,
      "qstart": true,
      "startable": "yes",
      "type": 0,
      "category": "Utilities",
      "beta": false,
      "deppkgs": null,
      "conflictpkgs": null,
      "depsers": null,
      "maintainer": "cwmoriarty",
      "maintainer_url": "https://github.com/cwmoriarty",
      "distributor": "cwmoriarty",
      "distributor_url": "${BASE_URL}/",
      "changelog": "${SPK_VERSION}: Lean v4.0 release with smaller SPK footprint, reqwest webhook TLS, cloud-placeholder guards, live Collector tree pruning, folder-scoped File Types, and lazy depth-capped subtrees for million-file volumes.",
      "arch": [
        "noarch",
        "all",
        "x86_64",
        "arm64",
        "aarch64",
        "rtd1296",
        "rtd1619",
        "rtd1619b",
        "armada37xx",
        "apollolake",
        "avoton",
        "braswell",
        "broadwell",
        "broadwellnk",
        "broadwellnkv2",
        "broadwellntbap",
        "bromolow",
        "cedarview",
        "denverton",
        "dockerx64",
        "epyc7002",
        "geminilake",
        "geminilakenk",
        "grantley",
        "kvmx64",
        "purley",
        "r1000",
        "r1000nk",
        "v1000",
        "v1000nk"
      ]
    }
  ]
}
EOF

cp "${REPO_DIR}/packages.json" "${REPO_DIR}/package-index"
cp "${REPO_DIR}/packages.json" "${DEST_ROOT}/packages.json"

cat <<EOF > "${DEST_ROOT}/index.html"
<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <meta name="color-scheme" content="dark light">
  <title>cpan.zip — Synology Package Repository</title>
  <style>
    :root {
      color-scheme: dark;
      --bg: #141415;
      --surface: #19191b;
      --raised: #232325;
      --hover: #2c2c2f;
      --border: rgba(237, 237, 237, 0.08);
      --border-strong: rgba(237, 237, 237, 0.16);
      --text: #ededed;
      --text-secondary: #a1a1a6;
      --text-muted: #85858b;
      --accent: #74c69d;
      --accent-subtle: rgba(116, 198, 157, 0.14);
      --ease: cubic-bezier(0.22, 1, 0.36, 1);
    }
    @media (prefers-color-scheme: light) {
      :root {
        color-scheme: light;
        --bg: #fafafa;
        --surface: #ffffff;
        --raised: #f4f4f5;
        --hover: #eaeaec;
        --border: rgba(23, 23, 23, 0.08);
        --border-strong: rgba(23, 23, 23, 0.16);
        --text: #171717;
        --text-secondary: #525252;
        --text-muted: #737373;
        --accent: #2d6a4f;
        --accent-subtle: rgba(45, 106, 79, 0.11);
      }
    }
    *, *::before, *::after { box-sizing: border-box; }
    body {
      margin: 0;
      padding: 48px 24px;
      font-family: -apple-system, BlinkMacSystemFont, "Inter", "Segoe UI", Roboto, sans-serif;
      font-size: 14px;
      line-height: 22px;
      background: var(--bg);
      color: var(--text);
      display: flex;
      justify-content: center;
      -webkit-font-smoothing: antialiased;
    }
    main { max-width: 720px; width: 100%; }
    h1 { font-size: 28px; line-height: 32px; font-weight: 500; letter-spacing: -0.02em; margin: 0 0 8px; }
    p.subtitle { color: var(--text-secondary); margin: 0 0 32px; }
    .card { background: var(--surface); border: 1px solid var(--border); border-radius: 12px; padding: 24px; margin-bottom: 16px; }
    .card-header { display: flex; align-items: center; justify-content: space-between; gap: 12px; margin-bottom: 12px; }
    .card-title { font-size: 16px; line-height: 24px; font-weight: 500; margin: 0; display: flex; align-items: center; gap: 12px; }
    .card-title img { width: 28px; height: 28px; border-radius: 6px; }
    .version-meta { font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace; font-size: 12px; color: var(--accent); background: var(--accent-subtle); padding: 2px 8px; border-radius: 4px; }
    .steps { margin: 0; padding-left: 20px; line-height: 28px; color: var(--text-secondary); }
    .steps strong { color: var(--text); font-weight: 500; }
    code { background: var(--raised); padding: 2px 8px; border-radius: 4px; border: 1px solid var(--border); font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace; font-size: 13px; color: var(--accent); }
    .spk-links { display: flex; flex-direction: column; gap: 8px; margin-top: 16px; }
    .spk-link { display: flex; justify-content: space-between; align-items: center; gap: 16px; background: var(--raised); border: 1px solid var(--border); padding: 12px 16px; border-radius: 8px; color: var(--text); text-decoration: none; font-size: 13px; transition: border-color 150ms var(--ease), background-color 150ms var(--ease); }
    .spk-link:hover { border-color: var(--border-strong); background: var(--hover); }
    .spk-label { display: flex; align-items: center; gap: 10px; }
    .spk-meta { font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace; font-variant-numeric: tabular-nums; font-size: 12px; color: var(--text-muted); white-space: nowrap; }
    .note { margin: 16px 0 0; font-size: 12px; color: var(--text-muted); }
    .note a { color: var(--accent); text-decoration: none; }
  </style>
</head>
<body>
  <main>
    <h1>cpan.zip</h1>
    <p class="subtitle">Synology DSM 7 package repository and direct SPK downloads for SynDirStat.</p>

    <div class="card">
      <div class="card-header">
        <h2 class="card-title">
          <img src="packages/syndirstat/icon_256.png" alt="">
          <span>SynDirStat</span>
        </h2>
        <span class="version-meta">v${SPK_VERSION}</span>
      </div>
      <p style="margin: 0; color: var(--text-secondary);">
        Storage visualizer and duplicate finder for Synology DSM 7. Maps volumes into Radial Sunburst and cushion treemaps, stages cleanup in the Collector Tray, tracks DSM bloat, finds exact, perceptual image, and video duplicates, and reclaims space via Btrfs reflink or #recycle.
      </p>

      <div class="spk-links">
        <a class="spk-link" href="packages/syndirstat/syn-dirstat-all-${VERSION}.spk">
          <span class="spk-label"><span><strong>Universal (noarch)</strong> — Recommended for DSM 7 models (x86_64 and ARM64)</span></span>
          <span class="spk-meta">${ALL_HR} · SPK</span>
        </a>
        <a class="spk-link" href="packages/syndirstat/syn-dirstat-x86_64-${VERSION}.spk">
          <span class="spk-label"><span><strong>x86_64</strong> — Intel and AMD 64-bit NAS models</span></span>
          <span class="spk-meta">${X86_HR} · SPK</span>
        </a>
        <a class="spk-link" href="packages/syndirstat/syn-dirstat-arm64-${VERSION}.spk">
          <span class="spk-label"><span><strong>ARM64</strong> — Realtek RTD1296, RTD1619b, and ARM 64-bit models</span></span>
          <span class="spk-meta">${ARM_HR} · SPK</span>
        </a>
      </div>

      <p class="note">
        Looking for macOS (FinderStat), Linux (LinDirStat), or Windows (DirStat)? Visit <a href="https://dirstat.app">dirstat.app</a>.
      </p>
    </div>

    <div class="card">
      <div class="card-header">
        <h2 class="card-title">Package Center source setup</h2>
      </div>
      <ol class="steps">
        <li>Log into Synology DSM (7.x) and open <strong>Package Center</strong>.</li>
        <li>Open <strong>Settings</strong> &rarr; <strong>Package Sources</strong> &rarr; <strong>Add</strong>.</li>
        <li>Name: <code>cpan.zip</code></li>
        <li>Location: <code>https://cpan.zip</code></li>
        <li>Click <strong>OK</strong>, then browse the <strong>Community</strong> tab.</li>
      </ol>
    </div>
  </main>
</body>
</html>
EOF

echo ">>> Updated cpan.zip repository at ${DEST_ROOT} for v${SPK_VERSION}"
