#!/bin/bash
set -euo pipefail

# Configuration
APP_NAME="Scribe"
BUNDLE_NAME="${APP_NAME}.app"
DMG_NAME="${APP_NAME}.dmg"
VOLUME_NAME="${APP_NAME}"

# Paths (relative to repo root)
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
BUILD_DIR="${REPO_ROOT}/target/release"
DIST_DIR="${REPO_ROOT}/dist"
STAGING_DIR="${REPO_ROOT}/target/macos-staging"

# Parse arguments
SKIP_BUILD=false
SKIP_DMG=false
VERSION=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --skip-build)
            SKIP_BUILD=true
            shift
            ;;
        --skip-dmg)
            SKIP_DMG=true
            shift
            ;;
        --version)
            VERSION="${2:?--version requires an argument}"
            shift 2
            ;;
        *)
            echo "Unknown argument: $1" >&2
            exit 1
            ;;
    esac
done

# Clean previous staging
rm -rf "${STAGING_DIR}"
mkdir -p "${STAGING_DIR}"

# --- Step 1: Build release binaries (unless --skip-build) ---
if [[ "$SKIP_BUILD" != "true" ]]; then
    echo "==> Building release binaries..."
    (cd "${REPO_ROOT}" && cargo build --release)
fi

# Verify binaries exist
for bin in scribe-client scribe-server scribe-cli; do
    if [[ ! -f "${BUILD_DIR}/${bin}" ]]; then
        echo "ERROR: ${BUILD_DIR}/${bin} not found. Run 'cargo build --release' first."
        exit 1
    fi
done

# --- Step 2: Assemble .app bundle ---
echo "==> Assembling ${BUNDLE_NAME}..."
APP_DIR="${STAGING_DIR}/${BUNDLE_NAME}"
CONTENTS="${APP_DIR}/Contents"
MACOS_DIR="${CONTENTS}/MacOS"
RESOURCES_DIR="${CONTENTS}/Resources"
LAUNCH_AGENTS_DIR="${CONTENTS}/Library/LaunchAgents"

mkdir -p "${MACOS_DIR}" "${RESOURCES_DIR}" "${LAUNCH_AGENTS_DIR}"

# Copy Info.plist
cp "${SCRIPT_DIR}/Info.plist" "${CONTENTS}/Info.plist"

# Inject version into staged Info.plist if --version was provided
if [[ -n "$VERSION" ]]; then
    sed -i '' \
        "/<key>CFBundleShortVersionString<\/key>/{n; s|<string>[^<]*</string>|<string>${VERSION}</string>|;}" \
        "${CONTENTS}/Info.plist"
fi

# Copy app executables and helper tools.
cp "${BUILD_DIR}/scribe-client" "${MACOS_DIR}/"
cp "${BUILD_DIR}/scribe-server"   "${MACOS_DIR}/"
cp "${BUILD_DIR}/scribe-cli"      "${MACOS_DIR}/scribe"
cp "${BUILD_DIR}/scribe-hook-helper" "${MACOS_DIR}/"

# Copy the app icon, built by compile-icon.sh, and the license for the primary
# font embedded in the client.
cp "${SCRIPT_DIR}/Assets.car" "${SCRIPT_DIR}/Scribe.icns" "${RESOURCES_DIR}/"
cp "${REPO_ROOT}/crates/scribe-client/assets/fonts/jetbrains-mono/OFL.txt" \
    "${RESOURCES_DIR}/JetBrainsMono-OFL.txt"

# Copy AI tool hook adapter scripts. The Mach-O helper binary lives in
# Contents/MacOS so notarization treats it as code, not a resource.
cp "${DIST_DIR}/ai-hook-claude.sh"     "${RESOURCES_DIR}/"
cp "${DIST_DIR}/ai-hook-statusline.sh" "${RESOURCES_DIR}/"
cp "${DIST_DIR}/setup-claude-hooks.sh" "${RESOURCES_DIR}/"
cp "${DIST_DIR}/ai-hook-codex.sh"      "${RESOURCES_DIR}/"
cp "${DIST_DIR}/setup-codex-hooks.sh"  "${RESOURCES_DIR}/"
cp "${DIST_DIR}/pi-extension.ts"       "${RESOURCES_DIR}/"
cp "${DIST_DIR}/setup-pi-extension.sh" "${RESOURCES_DIR}/"
chmod 755 \
    "${RESOURCES_DIR}/ai-hook-claude.sh" \
    "${RESOURCES_DIR}/ai-hook-statusline.sh" \
    "${RESOURCES_DIR}/setup-claude-hooks.sh" \
    "${RESOURCES_DIR}/ai-hook-codex.sh" \
    "${RESOURCES_DIR}/setup-codex-hooks.sh" \
    "${RESOURCES_DIR}/setup-pi-extension.sh"
cp -R "${DIST_DIR}/shell-integration" "${RESOURCES_DIR}/"
cp "${DIST_DIR}/macos/com.scribe.server.plist" "${LAUNCH_AGENTS_DIR}/"
cp "${DIST_DIR}/macos/com.scribe.server.alternate.plist" "${LAUNCH_AGENTS_DIR}/"

echo "==> ${BUNDLE_NAME} assembled at ${APP_DIR}"

if [[ "$SKIP_DMG" == "true" ]]; then
    exit 0
fi

# --- Step 3: Create DMG ---
echo "==> Creating DMG..."

DMG_STAGING="${STAGING_DIR}/dmg-contents"
mkdir -p "${DMG_STAGING}"

# Copy .app to DMG staging
cp -R "${APP_DIR}" "${DMG_STAGING}/"

# Create Applications symlink for drag-to-install
ln -s /Applications "${DMG_STAGING}/Applications"

# Remove any existing DMG
DMG_OUTPUT="${REPO_ROOT}/target/${DMG_NAME}"
rm -f "${DMG_OUTPUT}"

# Create DMG
hdiutil create \
    -volname "${VOLUME_NAME}" \
    -srcfolder "${DMG_STAGING}" \
    -ov \
    -format UDZO \
    "${DMG_OUTPUT}"

echo ""
echo "==> Done! DMG created at: ${DMG_OUTPUT}"
echo "    Size: $(du -h "${DMG_OUTPUT}" | cut -f1)"
