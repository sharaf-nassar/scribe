#!/bin/bash
# Build the release APK for one version, prove it carries the release key and
# write it with the manifest phones read to find it.
# Needs SCRIBE_ANDROID_KEYSTORE and SCRIBE_ANDROID_KEYSTORE_PASSWORD.
#
# SCRIBE_ANDROID_DEV_BUILD=1 instead builds without the key and writes nothing:
# the same build and the same checks bar the signer, for a pull request that
# must not see the key.
set -euo pipefail

VERSION="${1:?Usage: build-android-apk.sh <version>}"
DEV_BUILD="${SCRIBE_ANDROID_DEV_BUILD:-}"
if [[ -z "$DEV_BUILD" ]]; then
    : "${SCRIBE_ANDROID_KEYSTORE:?SCRIBE_ANDROID_KEYSTORE must be set}"
    : "${SCRIBE_ANDROID_KEYSTORE_PASSWORD:?SCRIBE_ANDROID_KEYSTORE_PASSWORD must be set}"
else
    # Gradle signs with the development key when this is unset.
    unset SCRIBE_ANDROID_KEYSTORE
fi

# SHA-256 of the release certificate. An APK signed by anything else will not
# install over a published one, so it must never reach a release.
RELEASE_CERT_SHA256="c3ff350e7a4c66f89f8cec881d11c7217595cfc39b9a2692103f8a13feef5f6f"

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
OUTPUT="${REPO_ROOT}/target/scribe-mobile.apk"
MANIFEST="${REPO_ROOT}/target/scribe-mobile.json"

# Android refuses to install over a higher version code, so the code is the
# version itself: 1.2.3 is 1002003. A pre-release suffix keeps its version's
# code. Android's ceiling is 2100000000.
if [[ ! "$VERSION" =~ ^([0-9]{1,4})\.([0-9]{1,3})\.([0-9]{1,3})([-+][0-9A-Za-z.-]+)?$ ]]; then
    echo "error: version '${VERSION}' is not MAJOR.MINOR.PATCH with MINOR and PATCH below 1000" >&2
    exit 1
fi
BUILD_NUMBER=$((10#${BASH_REMATCH[1]} * 1000000 + 10#${BASH_REMATCH[2]} * 1000 + 10#${BASH_REMATCH[3]}))
if ((BUILD_NUMBER < 1 || BUILD_NUMBER > 2100000000)); then
    echo "error: version '${VERSION}' gives version code ${BUILD_NUMBER}, outside 1..2100000000" >&2
    exit 1
fi

echo "==> Building Scribe for Android ${VERSION} (${BUILD_NUMBER})..."
cd "${REPO_ROOT}/apps/mobile"
flutter pub get --enforce-lockfile
# Only an APK signed to install over a released one looks for updates.
DEFINES=()
[[ -n "$DEV_BUILD" ]] || DEFINES+=(--dart-define=SCRIBE_UPDATES=true)
flutter build apk --release --target-platform android-arm64 \
    --build-name "$VERSION" --build-number "$BUILD_NUMBER" "${DEFINES[@]}"
BUILT="build/app/outputs/flutter-apk/app-release.apk"
rm -f "$OUTPUT" "$MANIFEST"

# Every signer, so a second one cannot ride along behind the right first one.
# The label before each digest differs between apksigner versions ("Signer #1"
# in build-tools 36, "V2 Signer:" in 37), so only the digest is read, and one
# certificate listed under several signing schemes counts once.
SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:?ANDROID_HOME must be set}}"
APKSIGNER="$(find "${SDK}/build-tools" -name apksigner | sort -V | tail -1)"
SIGNERS="$("$APKSIGNER" verify --print-certs "$BUILT" \
    | sed -n 's/^.*certificate SHA-256 digest: //p' | sort -u)"
if [[ -z "$SIGNERS" ]]; then
    echo "error: could not read the APK's signer from $("$APKSIGNER" version)" >&2
    exit 1
fi
if [[ -z "$DEV_BUILD" && "$SIGNERS" != "$RELEASE_CERT_SHA256" ]]; then
    echo "error: the APK is signed by '${SIGNERS}', not the release key alone" >&2
    exit 1
fi

# Newer phones map memory in 16 KB pages and cannot load a library laid out
# for 4 KB ones. NDK 28 lays libraries out for 16 KB; an older NDK picked up
# from ANDROID_NDK_HOME would not, and nothing else in the build would say so.
LIBS="$(mktemp -d)"
trap 'rm -rf "$LIBS"' EXIT
unzip -q "$BUILT" 'lib/*.so' -d "$LIBS"
while IFS= read -r library; do
    while IFS= read -r align; do
        if ((align < 0x4000)); then
            echo "error: ${library#"$LIBS"/} is laid out for pages below 16 KB" >&2
            exit 1
        fi
    done < <(readelf -lW "$library" | awk '$1 == "LOAD" { print $NF }')
done < <(find "$LIBS" -name '*.so')

if [[ -n "$DEV_BUILD" ]]; then
    echo "==> The development build passed; nothing was written."
    exit 0
fi

mkdir -p "$(dirname "$OUTPUT")"
cp "$BUILT" "$OUTPUT"
# What an installed app reads to learn whether this APK is newer than it is.
printf '{"version":"%s","version_code":%d,"size":%d,"sha256":"%s"}\n' \
    "$VERSION" "$BUILD_NUMBER" "$(stat -c %s "$OUTPUT")" \
    "$(sha256sum "$OUTPUT" | cut -d' ' -f1)" > "$MANIFEST"
echo "==> ${OUTPUT} is signed by the release key and laid out for 16 KB pages."
