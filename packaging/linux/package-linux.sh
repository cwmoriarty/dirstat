#!/usr/bin/env bash
set -euo pipefail

# Assemble LinDirStat Linux release artifacts (.tar.gz and .deb).
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/../.." && pwd)"
CARGO_VERSION="$(grep -m1 '^version = ' "${ROOT_DIR}/Cargo.toml" | cut -d'"' -f2 || true)"
VERSION="${1:-${CARGO_VERSION}}"
if [ -z "${VERSION}" ]; then
    echo "ERROR: Could not determine version from Cargo.toml or argument." >&2
    exit 1
fi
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

echo ">>> Building LinDirStat release binary (${DEB_ARCH})..."
(cd "${ROOT_DIR}" && cargo build --release -p lindirstat)

# 1. Tarball
TAR_STAGE="${OUT_DIR}/lindirstat-${VERSION}-linux-${DEB_ARCH}"
rm -rf "${TAR_STAGE}"
mkdir -p "${TAR_STAGE}/bin"
cp "${ROOT_DIR}/target/release/lindirstat" "${TAR_STAGE}/bin/lindirstat"
chmod 755 "${TAR_STAGE}/bin/lindirstat"
cp "${ROOT_DIR}/LICENSE" "${TAR_STAGE}/LICENSE"
cp "${ROOT_DIR}/THIRD_PARTY_NOTICES.md" "${TAR_STAGE}/THIRD_PARTY_NOTICES.md"
cp "${SCRIPT_DIR}/lindirstat.desktop" "${TAR_STAGE}/lindirstat.desktop"
cp "${SCRIPT_DIR}/lindirstat.png" "${TAR_STAGE}/lindirstat.png"
chmod 644 "${TAR_STAGE}/LICENSE" \
          "${TAR_STAGE}/THIRD_PARTY_NOTICES.md" \
          "${TAR_STAGE}/lindirstat.desktop" \
          "${TAR_STAGE}/lindirstat.png"
tar -C "${OUT_DIR}" -czf "${OUT_DIR}/lindirstat-${VERSION}-linux-${DEB_ARCH}.tar.gz" "lindirstat-${VERSION}-linux-${DEB_ARCH}"
rm -rf "${TAR_STAGE}"

# 2. Debian .deb package (when dpkg-deb is installed)
if command -v dpkg-deb >/dev/null 2>&1; then
    DEB_STAGE="${OUT_DIR}/deb-root"
    rm -rf "${DEB_STAGE}"
    mkdir -p "${DEB_STAGE}/DEBIAN" \
             "${DEB_STAGE}/usr/bin" \
             "${DEB_STAGE}/usr/share/applications" \
             "${DEB_STAGE}/usr/share/doc/lindirstat" \
             "${DEB_STAGE}/usr/share/icons/hicolor/256x256/apps" \
             "${DEB_STAGE}/usr/share/icons/hicolor/scalable/apps"

    cp "${ROOT_DIR}/target/release/lindirstat" "${DEB_STAGE}/usr/bin/lindirstat"
    chmod 755 "${DEB_STAGE}/usr/bin/lindirstat"
    cp "${SCRIPT_DIR}/lindirstat.desktop" "${DEB_STAGE}/usr/share/applications/lindirstat.desktop"
    cp "${ROOT_DIR}/LICENSE" "${DEB_STAGE}/usr/share/doc/lindirstat/copyright"
    cp "${ROOT_DIR}/THIRD_PARTY_NOTICES.md" "${DEB_STAGE}/usr/share/doc/lindirstat/THIRD_PARTY_NOTICES.md"
    cp "${SCRIPT_DIR}/lindirstat.png" "${DEB_STAGE}/usr/share/icons/hicolor/256x256/apps/lindirstat.png"
    cp "${ROOT_DIR}/web/public/app-icon.svg" "${DEB_STAGE}/usr/share/icons/hicolor/scalable/apps/lindirstat.svg"
    chmod 644 "${DEB_STAGE}/usr/share/applications/lindirstat.desktop" \
              "${DEB_STAGE}/usr/share/doc/lindirstat/copyright" \
              "${DEB_STAGE}/usr/share/doc/lindirstat/THIRD_PARTY_NOTICES.md" \
              "${DEB_STAGE}/usr/share/icons/hicolor/256x256/apps/lindirstat.png" \
              "${DEB_STAGE}/usr/share/icons/hicolor/scalable/apps/lindirstat.svg"

    WEBKIT_DEP="libwebkit2gtk-4.1-0 | libwebkit2gtk-4.0-37"
    if command -v ldd >/dev/null 2>&1; then
        LDD_OUT="$(ldd "${ROOT_DIR}/target/release/lindirstat" 2>/dev/null || true)"
        if printf '%s\n' "${LDD_OUT}" | grep -q 'libwebkit2gtk-4\.1\.so'; then
            WEBKIT_DEP="libwebkit2gtk-4.1-0"
        elif printf '%s\n' "${LDD_OUT}" | grep -q 'libwebkit2gtk-4\.0\.so'; then
            WEBKIT_DEP="libwebkit2gtk-4.0-37"
        fi
    fi

    INSTALLED_SIZE="$(du -sk "${DEB_STAGE}/usr" | awk '{print $1}')"

    cat <<EOF > "${DEB_STAGE}/DEBIAN/control"
Package: lindirstat
Version: ${VERSION}
Section: utils
Priority: optional
Architecture: ${DEB_ARCH}
Installed-Size: ${INSTALLED_SIZE}
Depends: ${WEBKIT_DEP}, libgtk-3-0
Recommends: xdg-utils, zenity | kdialog
Maintainer: cwmoriarty <https://github.com/cwmoriarty>
Description: Storage visualizer and duplicate finder for Linux
 Native desktop and browser-mode storage analyzer powered by the dirstat engine.
EOF
    chmod 644 "${DEB_STAGE}/DEBIAN/control"

    dpkg-deb --build --root-owner-group "${DEB_STAGE}" "${OUT_DIR}/lindirstat_${VERSION}_${DEB_ARCH}.deb"
    rm -rf "${DEB_STAGE}"
fi

echo ">>> Linux artifacts created in ${OUT_DIR}:"
ls -lh "${OUT_DIR}"
