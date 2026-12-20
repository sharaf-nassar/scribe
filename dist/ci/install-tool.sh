#!/usr/bin/env bash
# Only the CI hosts below have verified archives. Never put a download on PATH
# until its digest matches the one reviewed with this workflow.
set -euo pipefail

tool=${1:?expected just, cargo-deb or minisign}
platform="$(uname -s)-$(uname -m)"
case "$tool:$platform" in
    just:Linux-x86_64)
        asset=casey/just/releases/download/1.57.0/just-1.57.0-x86_64-unknown-linux-musl.tar.gz
        sha=45b548094283cb9739af8f13273b8cddeee869f5b4ef2bb631b1f311cb566155 ;;
    just:Darwin-arm64)
        asset=casey/just/releases/download/1.57.0/just-1.57.0-aarch64-apple-darwin.tar.gz
        sha=0381db216c2f97ce31d838a1562c1064dfbfa73f5a8a81581338a2cd9217df47 ;;
    cargo-deb:Linux-x86_64)
        asset=cargo-bins/cargo-quickinstall/releases/download/cargo-deb-3.8.0/cargo-deb-3.8.0-x86_64-unknown-linux-musl.tar.gz
        sha=32be3e8344e6179653dec41b65fc23c173446b4eac31f6ef5f5fd847c08a6bfb ;;
    cargo-deb:Linux-aarch64)
        asset=cargo-bins/cargo-quickinstall/releases/download/cargo-deb-3.8.0/cargo-deb-3.8.0-aarch64-unknown-linux-musl.tar.gz
        sha=c215a3b56fa591322efc282db288e6857b83e59e09236a83c8dd128d90e24888 ;;
    minisign:Linux-x86_64|minisign:Linux-aarch64)
        asset=jedisct1/minisign/releases/download/0.12/minisign-0.12-linux.tar.gz
        sha=9a599b48ba6eb7b1e80f12f36b94ceca7c00b7a5173c95c3efc88d9822957e73 ;;
    minisign:Darwin-arm64|minisign:Darwin-x86_64)
        # Universal binary avoids Homebrew source builds on Intel.
        asset=jedisct1/minisign/releases/download/2.0.1/minisign-2.0.1-macos.zip
        sha=ee31659a00637be255009ebfe056a3cd99d7fce08bc4e48dfdabf7e89c95aea6 ;;
    *) echo "Unsupported CI tool: $tool on $platform" >&2; exit 1 ;;
esac

bin=$(mktemp -d "$RUNNER_TEMP/$tool.XXXXXXXX")
cd "$bin"
curl -fsSL "https://github.com/$asset" -o archive
echo "$sha  archive" | shasum -a 256 -c -
case "$asset" in
    *.zip) unzip -q archive "$tool" ;;
    */minisign-*-linux.tar.gz) tar -xzf archive --strip-components=2 "minisign-linux/$(uname -m)/minisign" ;;
    *) tar -xzf archive "$tool" ;;
esac
test -x "$tool"
echo "$bin" >> "$GITHUB_PATH"
