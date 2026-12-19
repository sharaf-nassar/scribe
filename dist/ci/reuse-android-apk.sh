#!/bin/bash
# Carry the previous release's Android app into this one when nothing it is
# built from has changed since. Exits 0 with scribe-mobile.apk, its signature
# and scribe-mobile.json in the current directory, or 1 when the app has to be
# built. Anything unexpected also exits 1: building is always right.
set -euo pipefail

# Everything the APK is made from. apps/mobile holds its own Cargo.lock; the
# root Cargo.toml supplies the shared crate's dependency versions.
INPUTS=(
    apps/mobile
    crates/scribe-remote-core
    Cargo.toml
    dist/ci/build-android-apk.sh
    dist/ci/reuse-android-apk.sh
    .github/actions/mobile-toolchain
    .github/workflows/release.yml
)
FILES=(scribe-mobile.apk scribe-mobile.apk.minisig scribe-mobile.json)
# A refusal leaves nothing behind for the build to trip over.
trap 'status=$?; ((status == 0)) || rm -f "${FILES[@]}"' EXIT

PREVIOUS="$(gh release view --json tagName --jq .tagName)" || {
    echo "==> No previous release: building the app."
    exit 1
}
if ! git diff --quiet "refs/tags/${PREVIOUS}" HEAD -- "${INPUTS[@]}"; then
    echo "==> The app changed since ${PREVIOUS}: building it."
    exit 1
fi
patterns=()
for file in "${FILES[@]}"; do patterns+=(--pattern "$file"); done
if ! gh release download "$PREVIOUS" "${patterns[@]}"; then
    echo "==> ${PREVIOUS} carries no app: building it."
    exit 1
fi
for file in "${FILES[@]}"; do
    [[ -s "$file" ]] || { echo "==> ${PREVIOUS} lacks ${file}: building the app."; exit 1; }
done
# A manifest that does not describe this APK would send phones a file that
# fails their size check.
if [[ "$(sha256sum scribe-mobile.apk | cut -d' ' -f1)" != "$(jq -r .sha256 scribe-mobile.json)" ]]; then
    echo "==> ${PREVIOUS}'s app does not match its manifest: building it."
    exit 1
fi
echo "==> Unchanged since ${PREVIOUS}: reusing its app, $(jq -r .version scribe-mobile.json)."
