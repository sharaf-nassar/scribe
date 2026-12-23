# Keeping this fork in step with upstream

`gpui/` and `gpui_wgpu/` are upstream's `crates/gpui` and `crates/gpui_wgpu`
at the revision in `UPSTREAM`, with the directories listed there left out,
plus `scribe-retained.patch`. Nothing else is in them. The patch is the whole
of Scribe's change:

| Part | Files | Lines |
|---|---|---|
| Two new source files (`gpu_timing.rs`, `wgpu_renderer/retained_gpu.rs`) | 2 | +646 |
| Edits to upstream sources | 7 | +321 / −14 |
| Manifests (dropped `[[example]]`/`[[bench]]` targets, `taplo` layout) | 2 | +12 / −115 |
| Total | 11 | +979 / −129 |

Three files at the top of this directory are Scribe's own and are not derived
by the patch: `Cargo.toml` (a workspace manifest standing in for upstream's
root one), `rustfmt.toml` (a copy of upstream's) and `README.md`.

## Checking

```bash
tools/check-gpui-fork.sh        # also: just gpui-fork-check, part of just ready
```

It always checks that every Zed `rev` in the root `Cargo.toml` and in this
directory's manifests equals `UPSTREAM`, and that the patch reverse-applies to
the tree. When upstream at that revision is on disk it also rebuilds the tree
from upstream and the patch and compares every file. Cargo's own checkout
(`~/.cargo/git/checkouts/zed-*/<short rev>`, present after any `cargo fetch` or
build of this workspace) is found automatically; `GPUI_UPSTREAM_DIR=<zed
checkout>` names another. Without either the full comparison is skipped with a
message; `--require-upstream` turns that skip into a failure.

## Changing the fork without moving the pin

Edit the files under `gpui/` or `gpui_wgpu/`, then regenerate the patch and
commit both together:

```bash
tools/check-gpui-fork.sh --write-patch
```

## Moving to a new upstream revision

Run from the repository root. `ZED` is a Zed checkout at the new revision.

```bash
FORK=third_party/gpui-retained
OLD=$(sed -n 's/^revision = //p' "$FORK/UPSTREAM")
NEW=<new 40-character revision>
ZED=/path/to/zed
git -C "$ZED" checkout --detach "$NEW"

# 1. Replace both crates with upstream's, then drop what UPSTREAM lists.
#    -h copies the files behind upstream's per-crate LICENSE links.
rm -rf "${FORK:?}/gpui" "${FORK:?}/gpui_wgpu"
(cd "$ZED/crates" && tar -h -cf - gpui gpui_wgpu) | tar -C "$FORK" -xf -
for path in $(sed -n 's/^dropped = //p' "$FORK/UPSTREAM"); do
    rm -rf "${FORK:?}/${path:?}"
done
cp "$ZED/rustfmt.toml" "$FORK/rustfmt.toml"

# 2. Re-apply Scribe's changes. Hunks that no longer fit are written next to
#    their file as <file>.rej; everything else is applied.
git apply --reject --directory="$FORK" "$FORK/scribe-retained.patch"
find "$FORK" -name '*.rej'

# 3. Move every pin.
perl -pi -e "s/$OLD/$NEW/g" "$FORK/UPSTREAM" "$FORK/Cargo.toml" Cargo.toml NOTICE \
    tools/gpui-box-drawing-spike/Cargo.toml tools/gpui-font-fallback-spike/Cargo.toml \
    tools/gpui-window-opacity-spike/Cargo.toml

# 4. After resolving step 2's rejects (below): record the new patch and check.
GPUI_UPSTREAM_DIR="$ZED" tools/check-gpui-fork.sh --write-patch
```

The `.rej` files from step 2 are the to-do list. Apply each by hand, delete it,
and do not leave any behind: the check treats a stray file as a difference.

- `gpui/Cargo.toml` and `gpui_wgpu/Cargo.toml` usually reject, and are not worth
  merging by hand. Take upstream's manifest as copied, delete every
  `[[example]]` and `[[bench]]` table (their files are in the dropped
  directories), and let the `taplo-format` pre-commit hook lay it out.
- `gpui/src/window.rs`, `gpui/src/scene.rs` and
  `gpui_wgpu/src/wgpu_renderer.rs` change often upstream. Scribe's hunks there
  add self-contained items next to existing ones; the list under "Local
  changes" in `README.md` says what each file's change is for, which is what
  to preserve when the surrounding code has moved.
- The two new files never reject, but they call upstream internals and may
  stop compiling.

Then reconcile `Cargo.toml` in this directory with upstream's root manifest.
Each `[workspace.dependencies]` entry is a copy of upstream's entry of the same
name, except that upstream's path dependencies on other Zed crates are git
dependencies at the pinned revision here and `gpui` is the local member. This
prints upstream's current line for each one:

```bash
for dep in $(sed -n '/^\[workspace.dependencies\]/,/^\[workspace.lints/s/^\([A-Za-z0-9_-]*\) = .*/\1/p' "$FORK/Cargo.toml"); do
    grep -m1 -E "^$dep = " "$ZED/Cargo.toml" || echo "not in upstream's workspace: $dep"
done
```

A dependency the crates now inherit that this manifest lacks shows up as
`dependency.<name> was not found in workspace.dependencies` when the workspace
is built. `[workspace.lints]` is likewise a copy of upstream's.

Finally:

- Build and run the workspace gates (`just clippy`, `just test`); the fork is
  compiled only as a dependency of `scribe-client`, and no gate lints it alone.
- Run the retained-layer visual suites named in `README.md`.
- Review the `deny.toml` entries marked for review when the GPUI pin moves,
  and update "Provenance" in `README.md`.
