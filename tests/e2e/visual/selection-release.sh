#!/bin/bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe e2e container (use just e2e-func / e2e-visual)." >&2; exit 99; }
# e2e-timeout: 180
# e2e-env: SCRIBE_SHARED_PANE=1
# @lat: [[test#Test Harness#Visual E2E Tests#Terminal viewport navigation#A selection drag ends wherever the button is released]]
# Scripted E2E: a selection drag ends when the button is released, wherever the
# pointer is at that moment.
#
# The grid band used to end its own gestures from two listeners: one that fires
# while the band is hovered and the release bubbles to it, one that fires while
# it is not hovered. A release over something inside the band that stops the
# event — the find box — reached neither, so the drag stayed armed and the
# selection followed the next bare pointer move across the pane. A headless
# test drives the handlers directly and cannot see which of them a real
# release reaches; only a real pointer over the real window can.
#
# Both phases make the same measurement. Drag a selection, release, capture;
# then move the pointer with no button held to a far part of the grid and
# capture again. A selection that ended leaves the grid as it was. One that is
# still armed repaints every row between the two places.
#
#   2. release over the find box (the release a child of the band swallows);
#   3. release over the status bar (the release outside the band).
#
# The pointer is driven through XTEST (`xdotool`, no `--window`): GPUI reads
# input through XInput2 and ignores the synthetic events `--window` delivers.
#
# Requires the shared-pane rig, so `scribe-test` can fill the pane the client
# paints.
set -e

. /tests/visual/lib.bash

CLIENT_LOG="${SCRIBE_CLIENT_LOG:-/output/client.log}"
SERVER_LOG="${SCRIBE_SERVER_LOG:-/output/server.log}"

# Lit pixels the grid must hold before any phase runs: an unattached window
# reads a few hundred, a live pane showing a prompt reads thousands.
INK_MIN_PIXELS="${INK_MIN_PIXELS:-1500}"
STATUS_BAR_INSET_PX="${STATUS_BAR_INSET_PX:-20}"
POLL_TICKS="${POLL_TICKS:-20}"

# Bands excluded from `grid_diff`: the tab strip on top, and the status line
# and system-stats bar underneath, which repaint on timers of their own.
GRID_TOP_INSET_PX="${GRID_TOP_INSET_PX:-40}"
GRID_BOTTOM_INSET_PX="${GRID_BOTTOM_INSET_PX:-80}"

# Pixels a two-row drag must repaint for the phase to mean anything.
SELECTION_MIN_PX="${SELECTION_MIN_PX:-500}"
# Pixels a bare pointer move may change. Hover chrome under the pointer (the
# scrollbar, a link underline) stays in the low hundreds; a selection dragged
# across the pane repaints tens of thousands.
BARE_MOVE_MAX_PX="${BARE_MOVE_MAX_PX:-400}"

WIN_X=0
WIN_Y=0
WIN_W=0
WIN_H=0

fail() {
    echo "$1" >&2
    echo "--- client log tail ---" >&2
    tail -40 "$CLIENT_LOG" 2>/dev/null >&2 || true
    echo "--- server log tail ---" >&2
    tail -20 "$SERVER_LOG" 2>/dev/null >&2 || true
    exit 1
}

focus() {
    local wid
    wid=$(find_window)
    [ -n "$wid" ] || fail "FAIL: no Scribe window found"
    xdotool windowactivate --sync "$wid" 2>/dev/null \
        || xdotool windowfocus --sync "$wid" 2>/dev/null || true
    sleep 0.3
    eval "$(xdotool getwindowgeometry --shell "$wid")"
    WIN_X="$X"
    WIN_Y="$Y"
    WIN_W="$WIDTH"
    WIN_H="$HEIGHT"
}

# Capture the client window only; a full-screen scrot also catches the window
# manager's title bar.
capture() {
    focus
    sleep 0.4
    scrot -o /output/selection-release-fullscreen.png
    convert /output/selection-release-fullscreen.png \
        -crop "${WIN_W}x${WIN_H}+${WIN_X}+${WIN_Y}" +repage "$1"
}

# Differing pixels inside the terminal grid only.
grid_diff() {
    local h value
    h=$(( WIN_H - GRID_TOP_INSET_PX - GRID_BOTTOM_INSET_PX ))
    value=$(compare -metric AE \
        \( "$1" -crop "${WIN_W}x${h}+0+${GRID_TOP_INSET_PX}" +repage \) \
        \( "$2" -crop "${WIN_W}x${h}+0+${GRID_TOP_INSET_PX}" +repage \) \
        null: 2>&1 || true)
    printf '%s' "${value%%.*}"
}

# Press at grid point ($1,$2), drag to ($3,$4), carry on to window point
# ($5,$6) and let go there. Grid points are relative to the top of the grid.
drag_and_release_at() {
    xdotool mousemove --sync $(( WIN_X + $1 )) $(( WIN_Y + GRID_TOP_INSET_PX + $2 ))
    sleep 0.2
    xdotool mousedown 1
    sleep 0.2
    xdotool mousemove --sync $(( WIN_X + $3 )) $(( WIN_Y + GRID_TOP_INSET_PX + $4 ))
    sleep 0.3
    xdotool mousemove --sync $(( WIN_X + $5 )) $(( WIN_Y + $6 ))
    sleep 0.4
    xdotool mouseup 1
    sleep 0.5
}

# Move the pointer, no button held, to grid point ($1,$2) in two steps.
bare_move_to() {
    xdotool mousemove --sync $(( WIN_X + $1 )) $(( WIN_Y + GRID_TOP_INSET_PX + $2 ))
    sleep 0.3
    xdotool mousemove --sync $(( WIN_X + $1 + 20 )) $(( WIN_Y + GRID_TOP_INSET_PX + $2 + 20 ))
    sleep 0.6
}

# ── Phase 0: the shared pane is painted ───────────────────────────
ink=0
for _ in $(seq 1 "$POLL_TICKS"); do
    capture /output/release-00-attached.png
    ink=$(window_ink /output/release-00-attached.png)
    [ "$ink" -ge "$INK_MIN_PIXELS" ] && break
    sleep 0.5
done
if [ "$ink" -lt "$INK_MIN_PIXELS" ]; then
    fail "PHASE 0 FAIL: the client rendered no pane content ($ink lit px)"
fi
echo "PHASE 0 PASS: the client is attached to session $SESSION ($ink lit px)"

# ── Phase 1: rows to select ───────────────────────────────────────
scribe-test send "$SESSION" 'for i in $(seq 1 200); do echo "release-line-$i"; done; printf "RELEASE_%s\n" FILLED\n'
scribe-test wait-output "$SESSION" "RELEASE_FILLED" --timeout 20000
echo "PHASE 1 PASS: the pane is full of rows to select"

# ── Phase 2: released over the find box ───────────────────────────
focus
send_keys ctrl+shift+f
sleep 0.8
capture /output/release-01-find-open.png
# The find box sits at the top right of the pane.
drag_and_release_at 60 200 260 240 $(( WIN_W - 300 )) $(( GRID_TOP_INSET_PX + 16 ))
capture /output/release-02-over-find.png
bare_move_to 400 420
capture /output/release-03-over-find-moved.png
SELECTED=$(grid_diff /output/release-01-find-open.png /output/release-02-over-find.png)
MOVED=$(grid_diff /output/release-02-over-find.png /output/release-03-over-find-moved.png)
[ "${SELECTED:-0}" -ge "$SELECTION_MIN_PX" ] \
    || fail "PHASE 2 FAIL: the drag selected nothing ($SELECTED px changed)"
[ "${MOVED:-0}" -le "$BARE_MOVE_MAX_PX" ] \
    || fail "PHASE 2 FAIL: a selection released over the find box followed a bare pointer move ($MOVED px changed)"
echo "PHASE 2 PASS: released over the find box, the selection ($SELECTED px) stayed put ($MOVED px moved)"

# ── Phase 3: released off the grid, over the status bar ───────────
send_keys Escape
sleep 0.5
capture /output/release-04-find-closed.png
drag_and_release_at 60 300 260 340 260 $(( WIN_H - 15 ))
capture /output/release-05-off-grid.png
bare_move_to 500 60
capture /output/release-06-off-grid-moved.png
SELECTED=$(grid_diff /output/release-04-find-closed.png /output/release-05-off-grid.png)
MOVED=$(grid_diff /output/release-05-off-grid.png /output/release-06-off-grid-moved.png)
[ "${SELECTED:-0}" -ge "$SELECTION_MIN_PX" ] \
    || fail "PHASE 3 FAIL: the drag selected nothing ($SELECTED px changed)"
[ "${MOVED:-0}" -le "$BARE_MOVE_MAX_PX" ] \
    || fail "PHASE 3 FAIL: a selection released over the status bar followed a bare pointer move ($MOVED px changed)"
echo "PHASE 3 PASS: released over the status bar, the selection ($SELECTED px) stayed put ($MOVED px moved)"

echo ""
echo "PASS: visual selection-release test"
echo "  Inspect screenshots in test-output/:"
echo "    release-02-over-find.png / release-03-over-find-moved.png"
echo "    release-05-off-grid.png  / release-06-off-grid-moved.png"
