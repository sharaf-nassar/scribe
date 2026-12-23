#!/usr/bin/env bash
# Check that third_party/gpui-retained is exactly upstream GPUI at the pinned
# revision plus third_party/gpui-retained/scribe-retained.patch.
#
#   tools/check-gpui-fork.sh                     check
#   tools/check-gpui-fork.sh --require-upstream  fail, not skip, without upstream
#   tools/check-gpui-fork.sh --write-patch       regenerate the patch from the tree
#
# Two checks need nothing but this repository and always run:
#   - every Zed `rev` pinned in the root manifest and in the fork's own
#     manifests equals the revision recorded in UPSTREAM;
#   - the patch reverse-applies cleanly to the vendored tree, so an edit to a
#     patched hunk or to a fork-only file that the patch does not carry fails.
#
# The full check needs the upstream sources at that revision. It takes them
# from $GPUI_UPSTREAM_DIR (a Zed checkout), or else from cargo's git checkout
# cache, which any `cargo fetch`/`cargo build` of this workspace fills. It
# exports upstream's two crates, drops the directories UPSTREAM lists, applies
# the patch with no fuzz, and requires the result to equal the vendored tree
# file for file. Without upstream sources it says so and exits 0.
#
# The vendored tree is never written; --write-patch writes only the patch.

set -euo pipefail

repo_root=$(cd "$(dirname "$0")/.." && pwd)
fork_rel=third_party/gpui-retained
fork="$repo_root/$fork_rel"
patch_file="$fork/scribe-retained.patch"
upstream_file="$fork/UPSTREAM"

require_upstream=0
write_patch=0
for arg in "$@"; do
    case "$arg" in
        --require-upstream) require_upstream=1 ;;
        --write-patch) write_patch=1 ;;
        *)
            echo "usage: $0 [--require-upstream] [--write-patch]" >&2
            exit 2
            ;;
    esac
done

fail() {
    echo "gpui fork check: FAIL: $*" >&2
    exit 1
}

field() {
    sed -n "s/^$1 = //p" "$upstream_file"
}

revision=$(field revision)
crates_dir=$(field crates_dir)
read -r -a crates <<<"$(field crates)"
read -r -a dropped <<<"$(field dropped)"
[[ "$revision" =~ ^[0-9a-f]{40}$ ]] || fail "$upstream_file has no 40-character revision"
[ "${#crates[@]}" -gt 0 ] || fail "$upstream_file names no crates"

# ── Every Zed pin names the recorded revision ────────────────────────────
manifests=("$repo_root/Cargo.toml" "$fork/Cargo.toml")
for crate in "${crates[@]}"; do
    manifests+=("$fork/$crate/Cargo.toml")
done
pins=$(grep -HnE 'zed-industries/zed.*rev' "${manifests[@]}" || true)
[ -n "$pins" ] || fail "found no Zed revision pin in the root or fork manifests"
stray=$(printf '%s\n' "$pins" | grep -v "\"$revision\"" || true)
if [ -n "$stray" ]; then
    printf '%s\n' "$stray" >&2
    fail "the pins above do not name the revision in $fork_rel/UPSTREAM ($revision)"
fi

# ── Locate upstream at that revision ─────────────────────────────────────
upstream=""
if [ -n "${GPUI_UPSTREAM_DIR:-}" ]; then
    upstream="$GPUI_UPSTREAM_DIR"
    [ -d "$upstream/$crates_dir/${crates[0]}" ] \
        || fail "GPUI_UPSTREAM_DIR=$upstream has no $crates_dir/${crates[0]}"
else
    for candidate in "${CARGO_HOME:-$HOME/.cargo}"/git/checkouts/zed-*/"${revision:0:7}"*; do
        if [ -d "$candidate/$crates_dir/${crates[0]}" ]; then
            upstream="$candidate"
            break
        fi
    done
fi
if [ -n "$upstream" ] && head=$(git -C "$upstream" rev-parse HEAD 2>/dev/null); then
    [ "$head" = "$revision" ] || fail "$upstream is at $head, not $revision"
fi

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/upstream" "$stage/vendored"
# Keep git from treating the staging area as part of a repository above it.
export GIT_CEILING_DIRECTORIES="$stage"

# The vendored crates as git sees them: tracked files plus new ones that are
# not ignored, so build output inside the fork never enters the comparison.
(cd "$fork" && git ls-files -co --exclude-standard -z -- "${crates[@]}" \
    | tar --null -T - -cf -) | tar -C "$stage/vendored" -xf -

export_upstream() {
    # -h: upstream's per-crate LICENSE files are links into its repository
    # root; the vendored copies are the files themselves.
    (cd "$upstream/$crates_dir" && tar -h -cf - "${crates[@]}") | tar -C "$stage/upstream" -xf -
    local path
    for path in "${dropped[@]}"; do
        rm -rf "${stage:?}/upstream/$path"
    done
}

if [ "$write_patch" = 1 ]; then
    [ -n "$upstream" ] || fail "--write-patch needs upstream at $revision (set GPUI_UPSTREAM_DIR or run cargo fetch)"
    export_upstream
    # Fixed options so the output does not depend on the caller's git config.
    status=0
    (cd "$stage" && git -c core.quotepath=false -c diff.algorithm=myers diff --no-index \
        --no-color --no-ext-diff --no-textconv --no-renames --full-index -U3 \
        --src-prefix=a/ --dst-prefix=b/ upstream vendored) >"$stage/raw.patch" || status=$?
    [ "$status" -le 1 ] || fail "git diff failed with status $status"
    # `a/upstream/gpui/...` and `b/vendored/gpui/...` become `a/gpui/...` and
    # `b/gpui/...`, the layout the fork directory itself has. An added file
    # carries its new name on both sides, a deleted one its old name.
    sed -E -e 's#^(diff --git) a/(upstream|vendored)/(.*) b/(upstream|vendored)/(.*)$#\1 a/\3 b/\5#' \
        -e 's#^--- a/(upstream|vendored)/#--- a/#' \
        -e 's#^\+\+\+ b/(upstream|vendored)/#+++ b/#' \
        "$stage/raw.patch" >"$stage/new.patch"
    if [ -f "$patch_file" ] && cmp -s "$stage/new.patch" "$patch_file"; then
        echo "gpui fork check: $fork_rel/scribe-retained.patch is already current"
    else
        cp "$stage/new.patch" "$patch_file"
        echo "gpui fork check: wrote $fork_rel/scribe-retained.patch"
    fi
fi

[ -f "$patch_file" ] || fail "$fork_rel/scribe-retained.patch is missing"

# ── The patch still describes the vendored tree (needs no upstream) ──────
if ! (cd "$stage/vendored" && git apply --reverse --check "$patch_file") 2>"$stage/reverse.err"; then
    cat "$stage/reverse.err" >&2
    fail "the patch does not reverse-apply to $fork_rel: the tree was edited without regenerating it (tools/check-gpui-fork.sh --write-patch)"
fi

if [ -z "$upstream" ]; then
    message="upstream Zed sources at ${revision:0:12} are not in cargo's git checkout cache and GPUI_UPSTREAM_DIR is unset"
    [ "$require_upstream" = 0 ] || fail "$message"
    echo "gpui fork check: SKIP full comparison: $message."
    echo "gpui fork check: pins and patch are consistent with the vendored tree; run \`cargo fetch\` to enable the full check."
    exit 0
fi

# ── Upstream + patch == vendored tree ────────────────────────────────────
[ "$write_patch" = 1 ] || export_upstream
if ! (cd "$stage/upstream" && git apply "$patch_file") 2>"$stage/apply.err"; then
    cat "$stage/apply.err" >&2
    fail "the patch does not apply to upstream $revision"
fi
if ! diff -r "$stage/upstream" "$stage/vendored" >"$stage/tree.diff"; then
    sed -e "s#$stage/##g" "$stage/tree.diff" | head -40 >&2
    fail "$fork_rel differs from upstream + patch (first differences above); regenerate with tools/check-gpui-fork.sh --write-patch if the change is intended"
fi

summary=$(git apply --numstat "$patch_file" \
    | awk '{ added += $1; removed += $2 } END { printf "%d files, +%d/-%d lines", NR, added, removed }')
echo "gpui fork check: OK: $fork_rel == upstream ${revision:0:12} + patch ($summary)"
