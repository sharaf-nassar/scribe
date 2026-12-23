#!/bin/bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe visual e2e container." >&2; exit 99; }
# e2e-timeout: 420
# e2e-env: SCRIBE_SHARE_TAP=1
set -euo pipefail

# @lat: [[test#GPUI Workspace Drag]]
. /tests/visual/tab-geometry-common.bash

RECORD="${SHARE_WIRE_RECORD:-/output/share-wire.jsonl}"
CLIENT_LOG="${SCRIBE_CLIENT_LOG:-/output/client.log}"
ORACLE=/tests/visual/workspace-tree-oracle.py
PILL_CENTER_X=$(dev 44)
oracle() { python3 "$ORACLE" "$RECORD" "$@"; }

fail() {
    echo "FAIL: $1" >&2
    tail -80 "$CLIENT_LOG" >&2 || true
    oracle summary >&2 || true
    exit 1
}

windows() {
    xdotool search --onlyvisible --class '[Ss]cribe' 2>/dev/null \
        || xdotool search --onlyvisible --name '[Ss]cribe' 2>/dev/null || true
}

focus_window() {
    local wid=$1 info
    xdotool windowactivate --sync "$wid" 2>/dev/null \
        || xdotool windowfocus --sync "$wid" 2>/dev/null || true
    sleep 0.6
    info=$(xwininfo -id "$wid")
    WIN_X=$(printf '%s\n' "$info" | awk '/Absolute upper-left X/ { print $4 }')
    WIN_Y=$(printf '%s\n' "$info" | awk '/Absolute upper-left Y/ { print $4 }')
    WIN_W=$(printf '%s\n' "$info" | awk '/Width:/ { print $2; exit }')
    WIN_H=$(printf '%s\n' "$info" | awk '/Height:/ { print $2; exit }')
}

remember_source_geometry() {
    focus_window "$SOURCE_WID"
    import -window "$SOURCE_WID" +repage /output/workspace-cross-source.png
    S_X=$WIN_X; S_Y=$WIN_Y; S_W=$WIN_W; S_H=$WIN_H
    S_TOP=$(measure_bar_height /output/workspace-cross-source.png 0 100 workspace-cross-source)
    S_STATUS=$(measure_status_height /output/workspace-cross-source.png "$((S_H - 100))" 100 workspace-cross-source)
    S_GRID_H=$((S_H - S_TOP - S_STATUS))
}

remember_target_geometry() {
    focus_window "$TARGET_WID"
    import -window "$TARGET_WID" +repage /output/workspace-cross-target.png
    T_X=$WIN_X; T_Y=$WIN_Y; T_W=$WIN_W; T_H=$WIN_H
    T_TOP=$(measure_bar_height /output/workspace-cross-target.png 0 100 workspace-cross-target)
    T_STATUS=$(measure_status_height /output/workspace-cross-target.png "$((T_H - 100))" 100 workspace-cross-target)
    T_GRID_H=$((T_H - T_TOP - T_STATUS))
}

send_keys() {
    xdotool key --clearmodifiers "$@"
    sleep 0.6
}

palette() {
    focus_window "${2:-$SOURCE_WID}"
    send_keys ctrl+shift+p
    xdotool type --clearmodifiers --delay 8 "$1"
    sleep 0.3
    send_keys Return
}

reset_record() {
    : >"$RECORD"
    sleep 0.3
}

last_move() {
    python3 - "$RECORD" <<'PY'
import json, sys
found = None
for line in open(sys.argv[1]):
    try:
        row = json.loads(line)
    except ValueError:
        continue
    message = row.get("message", {})
    if row.get("dir") == "client" and message.get("type") == "MoveWorkspace":
        found = message
if found is None:
    raise SystemExit(1)
print(found["workspace_id"], found["target_workspace_id"])
PY
}

assert_move() {
    local want_source=$1 operation=$2 move source target
    # Check the capture, not the read: `read` succeeds on an empty here-string,
    # so a `|| fail` after it can never fire.
    move=$(last_move) || fail "no workspace move reached the wire"
    read -r source target <<<"$move"
    [ "$want_source" = "-" ] || [ "$source" = "$want_source" ] \
        || fail "move source $source did not match focused workspace $want_source"
    oracle assert-workspace-move "$source" "$target" "$operation" \
        >"/output/workspace-cross-$operation.json" \
        || fail "$operation move lacked atomic refresh/result/no-create evidence"
}

# A cancelled drag must leave its workspace where it was: no move into the
# sibling, and no tear-out into a new window either.
assert_no_departure() {
    [ "$(oracle count MoveWorkspace)" -eq 0 ] \
        || fail "$1 committed a cross-window move"
    [ "$(oracle count TransferWorkspace)" -eq 0 ] \
        || fail "$1 tore the held workspace out into a new window"
}

drag_hold_to_target() {
    local target_x=$1 target_y=$2 step
    xdotool mousemove --sync "$((S_X + PILL_CENTER_X))" "$((S_Y + S_TOP / 2))"
    xdotool mousedown 1
    xdotool mousemove_relative --sync -- 3 0
    for step in $(seq 1 12); do
        xdotool mousemove --sync \
            "$((S_X + PILL_CENTER_X + (target_x - S_X - PILL_CENTER_X) * step / 12))" \
            "$((S_Y + S_TOP / 2 + (target_y - S_Y - S_TOP / 2) * step / 12))"
        sleep 0.04
    done
    sleep 0.3
}

drag_to_target() {
    drag_hold_to_target "$1" "$2"
    xdotool mouseup 1
    sleep 1
}

# Give the first window two regions, then create a sibling process-window. The
# sibling remains a real GPUI client in the same process, which is exactly the
# enumeration the palette and X11 pointer route use.
SOURCE_WID=""
for _ in $(seq 1 75); do
    SOURCE_WID=$(windows | head -1)
    [ -n "$SOURCE_WID" ] && break
    sleep 0.2
done
[ -n "$SOURCE_WID" ] || fail "initial Scribe window never mapped"
focus_window "$SOURCE_WID"
oracle wait-leaves 1 1 >/dev/null || fail "initial workspace never became live"
send_keys ctrl+alt+backslash
LEAVES=$(oracle wait-leaves 2 1) || fail "source split never became live"
read -r _ SOURCE_B <<<"$LEAVES"
ORIGINAL_TREE=/output/workspace-round-trip-original.json
oracle wait-report >"$ORIGINAL_TREE" || fail "original source layout was never reported"
SOURCE_B_SESSION=$(oracle leaf "$SOURCE_B" | python3 -c 'import json, sys; print(json.load(sys.stdin)["session_ids"][0])')
SOURCE_WINDOW_ID=$(scribe windows | awk '$2 == 2 { print $1 }')
[ -n "$SOURCE_WINDOW_ID" ] || fail "source window identity missing"
send_keys ctrl+shift+n
for _ in $(seq 1 60); do
    mapfile -t mapped < <(windows)
    [ "${#mapped[@]}" -eq 2 ] && break
    sleep 0.3
done
[ "${#mapped[@]}" -eq 2 ] || fail "new sibling window never mapped"
TARGET_WID=""
for wid in "${mapped[@]}"; do [ "$wid" != "$SOURCE_WID" ] && TARGET_WID=$wid; done
[ -n "$TARGET_WID" ] || fail "could not identify sibling window"
# Keep both rectangles disjoint on the standard 1920x1080 Xvfb desktop (scaled
# with the desktop on a HiDPI run).
xdotool windowsize "$SOURCE_WID" "$(dev 800)" "$(dev 600)"
xdotool windowmove "$SOURCE_WID" "$(dev 80)" "$(dev 180)"
xdotool windowsize "$TARGET_WID" "$(dev 800)" "$(dev 600)"
xdotool windowmove "$TARGET_WID" "$(dev 1040)" "$(dev 180)"
sleep 1
remember_source_geometry
remember_target_geometry

# Palette edge and centre rows must reach the same cross-window transaction.
# Their exact centre sentence and edge-detail absence are frozen by the shared
# `workspace_move_entries`/`swap_hint_text` unit oracle; this run proves those
# rows are reachable and routed through the real command palette.
reset_record
palette "Move workspace right of workspace"
assert_move "$SOURCE_B" right
TARGET_WINDOW_ID=$(oracle first-frame-field client MoveWorkspace target_window_id)
echo "PHASE 1 PASS: palette edge move reached the sibling window"

# Reinsert B at its original edge while that exact tree is still in the source
# client's authorship history. Server success alone missed this regression:
# require the destination client to adopt and report the complete tree too.
for round in 1 2; do
    # Focus the transferred session by identity. Directional focus wraps and
    # would select the wrong region when the arrival already holds focus.
    scribe action --window "$TARGET_WINDOW_ID" focus-session "$SOURCE_B_SESSION"
    reset_record
    palette "Move workspace right of workspace" "$TARGET_WID"
    assert_move "$SOURCE_B" right
    python3 - "$RECORD" "$ORIGINAL_TREE" <<'PY' || fail "round-trip destination did not restore its original layout"
import json, runpy, sys, time
oracle = runpy.run_path("/tests/visual/workspace-tree-oracle.py")
with open(sys.argv[2]) as file:
    expected = json.load(file)
deadline = time.monotonic() + 15
while time.monotonic() < deadline:
    for row in oracle["rows"](sys.argv[1]):
        msg = oracle["message"](row)
        if row.get("dir") == "client" and msg.get("type") == "ReportWorkspaceTree" and msg.get("tree") == expected:
            raise SystemExit(0)
    time.sleep(0.2)
raise SystemExit(1)
PY
    # Leave the next phases' original one-region source fixture intact.
    scribe action --window "$SOURCE_WINDOW_ID" focus-session "$SOURCE_B_SESSION"
    reset_record
    palette "Move workspace right of workspace"
    assert_move "$SOURCE_B" right
    echo "PHASE 1.$round PASS: cached-tree round trip restored and re-reported the source layout"
done

# A centre swap cannot empty a source shell, so restore a second source region
# before exercising the palette's swap row.
focus_window "$SOURCE_WID"
send_keys ctrl+alt+backslash
LEAVES=$(oracle wait-leaves 2 1) || fail "source split for palette swap never became live"
read -r _ SOURCE_SWAP <<<"$LEAVES"
reset_record
palette "Swap workspace with workspace"
assert_move "$SOURCE_SWAP" swap
echo "PHASE 2 PASS: palette centre swap reached the sibling window"

# Give the source a third region after the palette operations so pointer cancel,
# blur, edge insertion, and centre swap all start with a non-sole source.
focus_window "$SOURCE_WID"
send_keys ctrl+alt+backslash
oracle wait-leaves 3 1 >/dev/null || fail "source split for pointer path never became live"
remember_source_geometry
remember_target_geometry
TARGET_CENTER_Y=$((T_Y + T_TOP + T_GRID_H / 2))

# Escape and blur both clear cross-window previews before release. A committed
# move here would be visible on the wire, so no frame is a stronger oracle than
# a screenshot of a fading overlay. Hold over the centre of the target's left
# region: the window's centre is the divider between its two regions, where no
# sibling preview resolves and the drag arms a tear-out instead.
PREVIEW_X=$((T_X + T_W / 4))
reset_record
drag_hold_to_target "$PREVIEW_X" "$TARGET_CENTER_Y"
# Not send_keys: its --clearmodifiers releases a held mouse button before the
# key, which drops the workspace instead of cancelling the drag.
xdotool key Escape
sleep 0.3
xdotool mouseup 1
sleep 0.5
assert_no_departure "Escape"

reset_record
drag_hold_to_target "$PREVIEW_X" "$TARGET_CENTER_Y"
xdotool windowactivate --sync "$TARGET_WID" 2>/dev/null || true
xdotool mouseup 1
sleep 0.5
assert_no_departure "blur"
echo "PHASE 3 PASS: Escape and blur clear sibling previews without a move"

# X11 pointer edge insert. The destination geometry is measured from its own
# painted chrome, never inferred from the source frame.
reset_record
focus_window "$SOURCE_WID"
drag_to_target "$((T_X + $(dev 18)))" "$TARGET_CENTER_Y"
assert_move - left
echo "PHASE 4 PASS: measured X11 pointer edge insert reached the sibling"

# The edge insert leaves two source regions. Split again, then centre-drop so
# the pointer path covers the same swap operation and shared wording as the
# palette route.
focus_window "$SOURCE_WID"
send_keys ctrl+alt+backslash
oracle wait-leaves 3 1 >/dev/null || fail "source split for pointer swap never became live"
remember_source_geometry
remember_target_geometry
TARGET_CENTER_X=$((T_X + T_W / 2))
TARGET_CENTER_Y=$((T_Y + T_TOP + T_GRID_H / 2))
reset_record
drag_to_target "$TARGET_CENTER_X" "$TARGET_CENTER_Y"
assert_move - swap
echo "PHASE 5 PASS: measured X11 pointer centre swap reached the sibling"

echo "PASS: cross-window palette and X11 workspace moves"
