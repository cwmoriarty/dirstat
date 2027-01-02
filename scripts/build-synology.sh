#!/usr/bin/env bash
set -euo pipefail

# Cross-compile SynDirStat static musl binaries (amd64 + arm64) with embedded Web UI.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
OUT_DIR="${ROOT_DIR}/build/bin"

mkdir -p "${OUT_DIR}"

if [ "${SKIP_WEB_BUILD:-0}" != "1" ]; then
    echo ">>> Building shared Web UI..."
    (cd "${ROOT_DIR}/web" && npm run build)
else
    echo ">>> Skipping Web UI build (SKIP_WEB_BUILD=1)"
fi

build_target() {
    local RUST_TARGET="$1"
    local ARCH_SUFFIX="$2"
    echo ">>> Building syndirstat for ${RUST_TARGET}..."
    if command -v cargo-zigbuild >/dev/null 2>&1; then
        (cd "${ROOT_DIR}" && cargo zigbuild --release -p syndirstat --target "${RUST_TARGET}")
    else
        (cd "${ROOT_DIR}" && cargo build --release -p syndirstat --target "${RUST_TARGET}")
    fi
    cp "${ROOT_DIR}/target/${RUST_TARGET}/release/syndirstat" "${OUT_DIR}/syndirstat-${ARCH_SUFFIX}"
    chmod 755 "${OUT_DIR}/syndirstat-${ARCH_SUFFIX}"
}

build_target "x86_64-unknown-linux-musl" "amd64"
build_target "aarch64-unknown-linux-musl" "arm64"

if [ ! -x "${OUT_DIR}/ffmpeg-amd64" ] || [ ! -x "${OUT_DIR}/ffmpeg-arm64" ]; then
    echo ">>> Building bundled LGPLv2.1 static ffmpeg binaries..."
    "${SCRIPT_DIR}/build-ffmpeg.sh"
fi

echo ">>> Built SynDirStat binaries:"
ls -lh "${OUT_DIR}"/syndirstat-* "${OUT_DIR}"/ffmpeg-*
