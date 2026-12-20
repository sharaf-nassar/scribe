#!/bin/bash
# Compile the macOS app icon into dist/macos/Assets.car and Scribe.icns. Run
# it, and check the result in, whenever icon.json or dist/scribe-icon-512.png
# changes. Needs actool from Xcode 26 or later.
#
# macOS 26 shrinks an icon that is not its own rounded square onto a gray tile,
# so the app's icon is an Icon Composer document: the art on its dark ground,
# which the system masks itself. Earlier systems draw the bitmaps actool puts
# in the same catalog, so every macOS shows one icon. Scribe.icns is actool's
# rendering of it, for whatever still reads CFBundleIconFile.
#
# Both files are checked in rather than built with the app: Xcode 26's actool
# crashes now and then on the macOS 15 hosts that build the release.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
WORK_DIR="$(mktemp -d -t scribe-icon)"
trap 'rm -rf "${WORK_DIR}"' EXIT

# An older actool rejects the document without saying its age is the reason.
ACTOOL_VERSION="$(xcrun actool --version \
    | plutil -extract 'com\.apple\.actool\.version.short-bundle-version' raw -o - - 2>/dev/null || true)"
if ! [[ "${ACTOOL_VERSION%%.*}" =~ ^[0-9]+$ ]] || ((${ACTOOL_VERSION%%.*} < 26)); then
    echo "error: needs actool from Xcode 26 or later (found: ${ACTOOL_VERSION:-none})" >&2
    exit 1
fi

# actool names the icon after the document; Info.plist's CFBundleIconName
# carries the same name.
ICON_DOC="${WORK_DIR}/Scribe.icon"
mkdir -p "${ICON_DOC}/Assets" "${WORK_DIR}/out"
cp "${SCRIPT_DIR}/icon.json" "${ICON_DOC}/icon.json"
cp "${SCRIPT_DIR}/../scribe-icon-512.png" "${ICON_DOC}/Assets/glyph.png"

xcrun actool "${ICON_DOC}" \
    --compile "${WORK_DIR}/out" \
    --output-format human-readable-text --notices --warnings --errors \
    --output-partial-info-plist "${WORK_DIR}/partial-info.plist" \
    --app-icon Scribe --include-all-app-icons \
    --enable-on-demand-resources NO \
    --development-region en \
    --target-device mac \
    --minimum-deployment-target 13.0 \
    --platform macosx

cp "${WORK_DIR}/out/Assets.car" "${WORK_DIR}/out/Scribe.icns" "${SCRIPT_DIR}/"
echo "Wrote ${SCRIPT_DIR}/Assets.car and Scribe.icns"
