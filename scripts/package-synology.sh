#!/usr/bin/env bash
set -euo pipefail

# SynDirStat SPK Assembler for Synology DSM 7 (v4.0.0-0001)
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
BUILD_BIN_DIR="${BUILD_DIR}/bin"
PACKAGING_DIR="${ROOT_DIR}/packaging/synology"
CARGO_VERSION="$(grep -m1 '^version = ' "${ROOT_DIR}/Cargo.toml" | cut -d'"' -f2 || true)"
VERSION="${1:-${CARGO_VERSION}}"
if [ -z "${VERSION}" ]; then
    echo "ERROR: Could not determine version from Cargo.toml or argument." >&2
    exit 1
fi
SPK_VERSION="${VERSION}-0001"
PACKAGES_OUTPUT="${ROOT_DIR}/packages/syndirstat"

mkdir -p "${PACKAGES_OUTPUT}"
rm -f "${PACKAGES_OUTPUT}"/syn-dirstat-*.spk

get_md5() {
    if command -v md5sum >/dev/null 2>&1; then
        md5sum "$1" | awk '{print $1}'
    else
        md5 -q "$1"
    fi
}

write_arch_wrapper() {
    local WRAPPER_PATH="$1"
    local BASE_NAME="$2"
    sed "s|__BASE__|${BASE_NAME}|g" << 'EOF' > "${WRAPPER_PATH}"
#!/bin/sh
ARCH="$(uname -m)"
DIR="$(cd "$(dirname "$0")" && pwd)"
case "$ARCH" in
    x86_64|amd64)
        exec "$DIR/__BASE__-amd64" "$@"
        ;;
    aarch64|arm64)
        exec "$DIR/__BASE__-arm64" "$@"
        ;;
    i386|i486|i586|i686|x86|arm|armv5*|armv6*|armv7*|armv8l)
        echo "ERROR: SynDirStat requires a 64-bit CPU (x86_64 or aarch64); 32-bit architecture '$ARCH' is not supported." >&2
        exit 1
        ;;
    *)
        echo "ERROR: Unsupported CPU architecture '$ARCH' (SynDirStat supports 64-bit x86_64 and aarch64 only)." >&2
        exit 1
        ;;
esac
EOF
    chmod 755 "${WRAPPER_PATH}"
}

build_spk() {
    local ARCH_NAME="$1"
    local ARCH_SUFFIX="$2"
    local SPK_ARCH_STRING="$3"
    local OUTPUT_SPK="${PACKAGES_OUTPUT}/syn-dirstat-${ARCH_NAME}-${VERSION}.spk"
    local WORK_DIR="${BUILD_DIR}/work_${ARCH_NAME}"

    echo ">>> Assembling SPK: ${OUTPUT_SPK} (Target: ${ARCH_NAME})..."
    rm -rf "${WORK_DIR}"
    mkdir -p "${WORK_DIR}/package/bin"
    mkdir -p "${WORK_DIR}/package/ui/images"
    mkdir -p "${WORK_DIR}/scripts"
    mkdir -p "${WORK_DIR}/conf"

    # 1. Copy binaries (syndirstat + bundled LGPLv2.1 ffmpeg)
    if [ "${ARCH_NAME}" = "all" ]; then
        for BIN_BASE in syndirstat ffmpeg; do
            cp "${BUILD_BIN_DIR}/${BIN_BASE}-amd64" "${WORK_DIR}/package/bin/${BIN_BASE}-amd64"
            cp "${BUILD_BIN_DIR}/${BIN_BASE}-arm64" "${WORK_DIR}/package/bin/${BIN_BASE}-arm64"
            chmod 755 "${WORK_DIR}/package/bin/${BIN_BASE}-amd64" "${WORK_DIR}/package/bin/${BIN_BASE}-arm64"
            write_arch_wrapper "${WORK_DIR}/package/bin/${BIN_BASE}" "${BIN_BASE}"
        done
    else
        for BIN_BASE in syndirstat ffmpeg; do
            cp "${BUILD_BIN_DIR}/${BIN_BASE}-${ARCH_SUFFIX}" "${WORK_DIR}/package/bin/${BIN_BASE}"
            chmod 755 "${WORK_DIR}/package/bin/${BIN_BASE}"
        done
    fi

    # 1b. Include LICENSE and third-party notices (MIT + Apache-2.0 + LGPLv2.1)
    cp "${ROOT_DIR}/LICENSE" "${WORK_DIR}/package/LICENSE"
    cp "${ROOT_DIR}/THIRD_PARTY_NOTICES.md" "${WORK_DIR}/package/THIRD_PARTY_NOTICES.md"
    chmod 644 "${WORK_DIR}/package/LICENSE" "${WORK_DIR}/package/THIRD_PARTY_NOTICES.md"

    # 2. UI config and icons
    cp "${PACKAGING_DIR}/ui/config" "${WORK_DIR}/package/ui/config"
    cp -r "${PACKAGING_DIR}/ui/images/"* "${WORK_DIR}/package/ui/images/"

    # 3. Create package.tgz
    export COPYFILE_DISABLE=1
    python3 -c "
import sys
sys.path.insert(0, '${SCRIPT_DIR}')
from build_spk import make_package_tgz
make_package_tgz('${WORK_DIR}/package', '${WORK_DIR}/package.tgz')
"

    # 4. Checksum & INFO
    local PKG_CHECKSUM
    PKG_CHECKSUM=$(get_md5 "${WORK_DIR}/package.tgz")
    echo "    package.tgz checksum: ${PKG_CHECKSUM}"

    sed \
        -e "s/^version=.*/version=\"${SPK_VERSION}\"/" \
        -e "s/{{ARCH}}/${SPK_ARCH_STRING}/g" \
        -e "s/{{CHECKSUM}}/${PKG_CHECKSUM}/g" \
        "${PACKAGING_DIR}/INFO.template" > "${WORK_DIR}/INFO"

    cp "${PACKAGING_DIR}/PACKAGE_ICON.PNG" "${WORK_DIR}/"
    cp "${PACKAGING_DIR}/PACKAGE_ICON_256.PNG" "${WORK_DIR}/"
    cp -r "${PACKAGING_DIR}/scripts/"* "${WORK_DIR}/scripts/"
    cp -r "${PACKAGING_DIR}/conf/"* "${WORK_DIR}/conf/"
    chmod 755 "${WORK_DIR}/scripts/"*

    # 5. Assemble SPK archive as POSIX GNU tar
    python3 "${SCRIPT_DIR}/build_spk.py" "${WORK_DIR}" "${OUTPUT_SPK}"
    echo "    Created: ${OUTPUT_SPK} ($(du -h "${OUTPUT_SPK}" | cut -f1))"
    file "${OUTPUT_SPK}"
}

X86_ARCHS="x86_64 apollolake avoton braswell broadwell broadwellnk broadwellnkv2 broadwellntbap bromolow cedarview denverton dockerx64 epyc7002 geminilake geminilakenk grantley kvmx64 purley r1000 r1000nk v1000 v1000nk"
build_spk "x86_64" "amd64" "${X86_ARCHS}"

ARM64_ARCHS="arm64 aarch64 rtd1296 rtd1619 rtd1619b armada37xx"
build_spk "arm64" "arm64" "${ARM64_ARCHS}"

build_spk "all" "amd64" "noarch"

ALL_SPK="${PACKAGES_OUTPUT}/syn-dirstat-all-${VERSION}.spk"
ALL_BYTES=$(stat -f%z "${ALL_SPK}" 2>/dev/null || stat -c%s "${ALL_SPK}")
MAX_BYTES=$((28 * 1024 * 1024))
if [ "${ALL_BYTES}" -ge "${MAX_BYTES}" ]; then
    echo "ERROR: ${ALL_SPK} is ${ALL_BYTES} bytes (exceeds 28 MB budget ${MAX_BYTES})" >&2
    exit 1
fi

echo "======================================================"
echo " All Synology SPK packages generated (< 28 MB verified):"
ls -lh "${PACKAGES_OUTPUT}"/*.spk
echo "======================================================"
