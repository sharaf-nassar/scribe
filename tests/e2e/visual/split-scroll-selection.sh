#!/bin/bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe e2e container (use just e2e-func / e2e-visual)." >&2; exit 99; }
# e2e-timeout: 180
# e2e-env: SCRIBE_SHARED_PANE=1
# @lat: [[test#Test Harness#Visual E2E Tests#Terminal viewport navigation#A selection in the split-scroll pin is painted on its own row]]
# Scripted E2E: a selection made inside the split-scroll pin is highlighted on
# the row that was clicked.
#
# With `terminal.scroll_pin` on, an AI pane that is scrolled back keeps its
# live tail pinned to the bottom rows. Those rows show live lines while the
# rows above them show history, so "which grid line is on this row" has two
# answers in one viewport. The click lookup knew that; the code that turns a
# selected line back into a painted row did not, and added the scroll offset
# to it. A double-click on a pinned row therefore copied the right word and
# highlighted a row several lines lower, or none at all.
#
# Only pixels show that: the selection model holds the right line either way.
# So this pins the tail for real, double-clicks a word on the last pinned row,
# and requires everything the click repainted to be one text row tall and to
# contain the point that was clicked.
#
# The pointer and keyboard go through XTEST (`xdotool`, no `--window`).
#
# Requires the shared-pane rig: `scribe-test` fills the pane the client paints,
# and the hook helper marks that same session as an AI pane.
set -e

. /tests/visual/lib.bash

CLIENT_LOG="${SCRIBE_CLIENT_LOG:-/output/client.log}"
SERVER_LOG="${SCRIBE_SERVER_LOG:-/output/server.log}"
CONFIG_FILE="${XDG_CONFIG_HOME:?the entrypoint must export XDG_CONFIG_HOME}/scribe/config.toml"
# The hook channel's endpoint IS the server socket; `scribe-hook-helper` needs
# no daemon, only the path and a session id in its environment.
HOOK_SOCK="${SCRIBE_RUNTIME_DIR:-/run/user/$(id -u)/scribe}/server.sock"

INK_MIN_PIXELS="${INK_MIN_PIXELS:-1500}"
STATUS_BAR_INSET_PX="${STATUS_BAR_INSET_PX:-20}"
POLL_TICKS="${POLL_TICKS:-20}"

# Bands outside the grid: the tab strip on top, and the status line and
# system-stats bar underneath.
GRID_TOP_INSET_PX="${GRID_TOP_INSET_PX:-40}"
GRID_BOTTOM_INSET_PX="${GRID_BOTTOM_INSET_PX:-80}"

# Tallest a one-row highlight may be. A text row is about 19 px; two rows, or a
# highlight on one row plus a stray mark on another, is taller than this.
ONE_ROW_MAX_PX="${ONE_ROW_MAX_PX:-40}"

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
    scrot -o /output/pin-selection-fullscreen.png
    convert /output/pin-selection-fullscreen.png \
        -crop "${WIN_W}x${WIN_H}+${WIN_X}+${WIN_Y}" +repage "$1"
}

# Post one provider hook event for $SESSION straight to the server, exactly as
# a real AI tool's hook adapter would.
hook() {
    SCRIBE_HOOK_SOCK="$HOOK_SOCK" SCRIBE_SESSION_ID="$SESSION" scribe-hook-helper "$@"
    sleep 1.0
}

# `<height> <x> <y>` of a `WxH+X+Y` geometry, or nothing when it is not one.
geometry_fields() {
    printf '%s' "$1" | sed -n -E 's/^[0-9]+x([0-9]+)\+([0-9]+)\+([0-9]+)$/\1 \2 \3/p'
}

# ── Phase 0: the shared pane is painted ───────────────────────────
ink=0
for _ in $(seq 1 "$POLL_TICKS"); do
    capture /output/pin-00-attached.png
    ink=$(window_ink /output/pin-00-attached.png)
    [ "$ink" -ge "$INK_MIN_PIXELS" ] && break
    sleep 0.5
done
if [ "$ink" -lt "$INK_MIN_PIXELS" ]; then
    fail "PHASE 0 FAIL: the client rendered no pane content ($ink lit px)"
fi
echo "PHASE 0 PASS: the client is attached to session $SESSION ($ink lit px)"

# ── Phase 1: scrollback to scroll into, on an AI pane with the pin on ──
scribe-test send "$SESSION" 'for i in $(seq 1 200); do echo "pin-line-$i"; done; printf "PIN_%s\n" FILLED\n'
scribe-test wait-output "$SESSION" "PIN_FILLED" --timeout 20000
RELOADS=$(count_log "config hot-reloaded")
printf '[terminal]\nscroll_pin = true\n' >"$CONFIG_FILE"
wait_for_log_growth "config hot-reloaded" "$RELOADS" \
    || fail "PHASE 1 FAIL: scroll_pin = true did not hot-reload"
sleep 0.3
hook --provider=claude_code --event=state_changed --state=processing
echo "PHASE 1 PASS: 200 rows of scrollback on an AI pane, split-scroll enabled"

# ── Phase 2: scroll back, so the live tail is pinned ──────────────
focus
MOVES=$(count_log "terminal scrollback moved")
send_keys shift+Prior
wait_for_log_growth "terminal scrollback moved" "$MOVES" \
    || fail "PHASE 2 FAIL: shift+PageUp did not scroll the pane"
LINE=$(last_log_line "terminal scrollback moved")
case "$LINE" in
    *"pin_rows=0"*) fail "PHASE 2 FAIL: scrolled back, but split-scroll pinned no rows: $LINE" ;;
    *"pin_rows="*) ;;
    *) fail "PHASE 2 FAIL: the scroll reported no pin_rows: $LINE" ;;
esac
sleep 1.5
capture /output/pin-01-pinned.png
echo "PHASE 2 PASS: scrolled back with the live tail pinned (${LINE##*scrollback moved })"

# ── Phase 3: a double-click on a pinned row highlights that row ───
# The pinned tail is the lowest text in the grid. Find its ink in the grid's
# last 160 px and aim at the bottom text row, a little way into the line.
GRID_H=$(( WIN_H - GRID_TOP_INSET_PX - GRID_BOTTOM_INSET_PX ))
BAND_TOP=$(( GRID_TOP_INSET_PX + GRID_H - 160 ))
INK_BOX=$(convert /output/pin-01-pinned.png -crop "300x160+0+${BAND_TOP}" +repage \
    -fuzz 8% -transparent '#0e0e10' -alpha extract -trim -format '%wx%h%X%Y' info: 2>/dev/null || true)
read -r INK_H INK_X INK_Y <<<"$(geometry_fields "$INK_BOX")"
[ -n "${INK_Y:-}" ] || fail "PHASE 3 FAIL: found no text in the pinned band ($INK_BOX)"
CLICK_X=$(( INK_X + 30 ))
CLICK_Y=$(( BAND_TOP + INK_Y + INK_H - 6 ))
xdotool mousemove --sync $(( WIN_X + CLICK_X )) $(( WIN_Y + CLICK_Y ))
sleep 0.3
xdotool click --repeat 2 --delay 80 1
sleep 0.8
capture /output/pin-02-selected.png
# Everything the double-click changed in the left of the grid, as one box.
CHANGED_BOX=$(convert /output/pin-01-pinned.png /output/pin-02-selected.png \
    -compose difference -composite \
    -crop "400x${GRID_H}+0+${GRID_TOP_INSET_PX}" +repage \
    -threshold 5% -trim -format '%wx%h%X%Y' info: 2>/dev/null || true)
read -r CHANGED_H _ CHANGED_Y <<<"$(geometry_fields "$CHANGED_BOX")"
[ -n "${CHANGED_Y:-}" ] \
    || fail "PHASE 3 FAIL: the double-click on a pinned row painted no highlight ($CHANGED_BOX)"
TOP=$(( GRID_TOP_INSET_PX + CHANGED_Y ))
BOTTOM=$(( TOP + CHANGED_H ))
if [ "$CLICK_Y" -lt "$TOP" ] || [ "$CLICK_Y" -gt "$BOTTOM" ] || [ "$CHANGED_H" -gt "$ONE_ROW_MAX_PX" ]; then
    fail "PHASE 3 FAIL: the highlight spans window rows $TOP..$BOTTOM, the pinned row clicked is at $CLICK_Y"
fi
echo "PHASE 3 PASS: the highlight (rows $TOP..$BOTTOM) is on the pinned row clicked at $CLICK_Y"

echo ""
echo "PASS: visual split-scroll selection test"
echo "  Inspect screenshots in test-output/:"
echo "    pin-01-pinned.png   — scrolled back, live tail pinned"
echo "    pin-02-selected.png — the double-clicked word, highlighted in place"
