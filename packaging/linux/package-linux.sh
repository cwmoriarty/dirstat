#!/usr/bin/env bash
set -euo pipefail

# Assemble LinDirStat Linux release artifacts (.tar.gz, .deb, and optional .AppImage).
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/../.." && pwd)"
VERSION="3.3.0"
ARCH_UNAME="$(uname -m)"
case "${ARCH_UNAME}" in
    x86_64|amd64) DEB_ARCH="amd64" ;;
    aarch64|arm64) DEB_ARCH="arm64" ;;
    *) DEB_ARCH="${ARCH_UNAME}" ;;
esac

OUT_DIR="${ROOT_DIR}/build/linux"
mkdir -p "${OUT_DIR}"

echo ">>> Building shared Web UI..."
(cd "${ROOT_DIR}/web" && npm run build)

echo ">>> Ensuring MobileNetV3-Small ONNX model is available..."
"${ROOT_DIR}/scripts/fetch-onnx-model.sh"

echo ">>> Building LinDirStat release binary (${DEB_ARCH})..."
(cd "${ROOT_DIR}" && cargo build --release -p lindirstat)

# 1. Tarball
TAR_STAGE="${OUT_DIR}/lindirstat-${VERSION}-linux-${DEB_ARCH}"
rm -rf "${TAR_STAGE}"
mkdir -p "${TAR_STAGE}/bin" "${TAR_STAGE}/models"
cp "${ROOT_DIR}/target/release/lindirstat" "${TAR_STAGE}/bin/lindirstat"
chmod 755 "${TAR_STAGE}/bin/lindirstat"
cp "${ROOT_DIR}/build/models/mobilenetv3.onnx" "${TAR_STAGE}/models/mobilenetv3.onnx"
cp "${SCRIPT_DIR}/lindirstat.desktop" "${TAR_STAGE}/lindirstat.desktop"
tar -C "${OUT_DIR}" -czf "${OUT_DIR}/lindirstat-${VERSION}-linux-${DEB_ARCH}.tar.gz" "lindirstat-${VERSION}-linux-${DEB_ARCH}"
rm -rf "${TAR_STAGE}"

# 2. Debian .deb package (when dpkg-deb is installed)
if command -v dpkg-deb >/dev/null 2>&1; then
    DEB_STAGE="${OUT_DIR}/deb-root"
    rm -rf "${DEB_STAGE}"
    mkdir -p "${DEB_STAGE}/DEBIAN" \
             "${DEB_STAGE}/usr/bin" \
             "${DEB_STAGE}/usr/share/applications" \
             "${DEB_STAGE}/usr/share/lindirstat/models" \
             "${DEB_STAGE}/usr/share/icons/hicolor/256x256/apps"

    cp "${ROOT_DIR}/target/release/lindirstat" "${DEB_STAGE}/usr/bin/lindirstat"
    chmod 755 "${DEB_STAGE}/usr/bin/lindirstat"
    cp "${SCRIPT_DIR}/lindirstat.desktop" "${DEB_STAGE}/usr/share/applications/lindirstat.desktop"
    cp "${ROOT_DIR}/build/models/mobilenetv3.onnx" "${DEB_STAGE}/usr/share/lindirstat/models/mobilenetv3.onnx"
    cp "${ROOT_DIR}/packaging/synology/PACKAGE_ICON_256.PNG" "${DEB_STAGE}/usr/share/icons/hicolor/256x256/apps/lindirstat.png"

    cat <<EOF > "${DEB_STAGE}/DEBIAN/control"
Package: lindirstat
Version: ${VERSION}
Section: utils
Priority: optional
Architecture: ${DEB_ARCH}
Depends: libwebkit2gtk-4.1-0 | libwebkit2gtk-4.0-37, libgtk-3-0
Maintainer: cwmoriarty <https://github.com/cwmoriarty>
Description: Storage visualizer and multi-tier duplicate finder for Linux
 Native desktop and browser-mode storage analyzer powered by the dirstat engine.
EOF

    dpkg-deb --build --root-owner-group "${DEB_STAGE}" "${OUT_DIR}/lindirstat_${VERSION}_${DEB_ARCH}.deb"
    rm -rf "${DEB_STAGE}"
fi

echo ">>> Linux artifacts created in ${OUT_DIR}:"
ls -lh "${OUT_DIR}"
