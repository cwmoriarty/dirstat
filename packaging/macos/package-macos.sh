#!/usr/bin/env bash
set -euo pipefail

# Assemble FinderStat.app and FinderStat-<version>-<arch>.dmg on macOS.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/../.." && pwd)"
CARGO_VERSION="$(grep -m1 '^version = ' "${ROOT_DIR}/Cargo.toml" | cut -d'"' -f2 || true)"
VERSION="${1:-${CARGO_VERSION}}"
if [ -z "${VERSION}" ]; then
    echo "ERROR: Could not determine version from Cargo.toml or argument." >&2
    exit 1
fi
ARCH="$(uname -m)"
OUT_DIR="${ROOT_DIR}/build/macos"
APP_DIR="${OUT_DIR}/FinderStat.app"
DMG_PATH="${OUT_DIR}/FinderStat-${VERSION}-${ARCH}.dmg"

echo ">>> Building shared Web UI..."
(cd "${ROOT_DIR}/web" && npm run build)

echo ">>> Building FinderStat release binary (${ARCH})..."
(cd "${ROOT_DIR}" && cargo build --release -p finderstat)

echo ">>> Assembling ${APP_DIR}..."
rm -rf "${APP_DIR}" "${DMG_PATH}"
mkdir -p "${APP_DIR}/Contents/MacOS" "${APP_DIR}/Contents/Resources"

cp "${ROOT_DIR}/target/release/finderstat" "${APP_DIR}/Contents/MacOS/finderstat"
chmod 755 "${APP_DIR}/Contents/MacOS/finderstat"
cp "${SCRIPT_DIR}/Info.plist" "${APP_DIR}/Contents/Info.plist"
chmod 644 "${APP_DIR}/Contents/Info.plist"
if [ -x "/usr/libexec/PlistBuddy" ]; then
    /usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString ${VERSION}" "${APP_DIR}/Contents/Info.plist"
    /usr/libexec/PlistBuddy -c "Set :CFBundleVersion ${VERSION}" "${APP_DIR}/Contents/Info.plist"
fi
if [ ! -f "${SCRIPT_DIR}/FinderStat.icns" ]; then
    echo "ERROR: Missing required app icon: ${SCRIPT_DIR}/FinderStat.icns" >&2
    exit 1
fi
cp "${SCRIPT_DIR}/FinderStat.icns" "${APP_DIR}/Contents/Resources/FinderStat.icns"
chmod 644 "${APP_DIR}/Contents/Resources/FinderStat.icns"
cp "${ROOT_DIR}/LICENSE" "${APP_DIR}/Contents/Resources/LICENSE"
cp "${ROOT_DIR}/THIRD_PARTY_NOTICES.md" "${APP_DIR}/Contents/Resources/THIRD_PARTY_NOTICES.md"
chmod 644 "${APP_DIR}/Contents/Resources/LICENSE" \
          "${APP_DIR}/Contents/Resources/THIRD_PARTY_NOTICES.md"

# Ad-hoc code sign for clean local launch on Apple Silicon
if command -v codesign >/dev/null 2>&1; then
    codesign --force --deep --sign - "${APP_DIR}"
fi

echo ">>> Creating disk image ${DMG_PATH}..."
STAGE_DIR="${OUT_DIR}/dmg-stage"
rm -rf "${STAGE_DIR}"
mkdir -p "${STAGE_DIR}"
cp -R "${APP_DIR}" "${STAGE_DIR}/FinderStat.app"
ln -s /Applications "${STAGE_DIR}/Applications"

hdiutil create \
    -volname "FinderStat ${VERSION}" \
    -srcfolder "${STAGE_DIR}" \
    -ov \
    -format UDZO \
    "${DMG_PATH}"

rm -rf "${STAGE_DIR}"
echo ">>> Created ${DMG_PATH} ($(du -h "${DMG_PATH}" | cut -f1))"
