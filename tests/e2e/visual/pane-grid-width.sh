#!/bin/bash
# e2e-env: SCRIBE_SHARED_PANE=1
# @lat: [[test#Visual E2E Tests#Published columns fit one rendered row]]
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe e2e container (use just e2e-func / e2e-visual)." >&2; exit 99; }
set -e

. /tests/visual/lib.bash

# Visual E2E: the columns the client publishes must be the columns it paints.
#
# The client owns no PTY. It measures its grid band, divides by the cell box,
# and tells the server "this pane is N columns wide"; the server sets that on
# the PTY and every application right-pads to it. If the client's arithmetic
# reserves even one column more than the pane can paint, the last cell of every
# full-width line lands outside the pane's `overflow_hidden` box, the terminal
# wraps it, and output like pre-commit's status column breaks across two rows
# ("Passed" rendered as "Pa" + "ssed"). Nothing in the suite checked that the
# published width and the painted width are the same number.
#
# Oracle: ink ROWS, measured from the probe line's screenshot band and
# compared against itself. The band is cut from the grid rect the client logs
# beside the published size, so the pane card's outline, which runs down every
# row on both sides, cannot read as ink. A line of exactly N characters must
# occupy one row; a line of N+1 must occupy two. Running both in one pass with
# one threshold makes the check self-calibrating — there is no absolute pixel
# budget to tune, and the N+1 case is the positive control proving the
# measurement can see a wrap at all.
#
# Rows alone cannot see an over-published width: the PTY and the client's own
# grid both widen with it, so nothing wraps and the last cell is only clipped.
# Phase 1 therefore also requires the Nth character to paint its own cell, by
# how much further right the N-character line's ink reaches than the N-1 one's.
#
# The probe hides DECTCEM cursor paint, starts on row 6 rather than row 0, and
# moves the shell prompt below its two-row crop. That keeps cursor blink,
# autowrap scrolling, and prompt ink out of the measurement.
#
# Phases:
#   0. read the cols the client published, and confirm the PTY agrees;
#   1. N-1 and N characters each paint exactly one row, and the Nth is on it;
#   2. N+1 characters paint two — the wrap detector works.
#
# Requires: the shared-pane visual rig, which exports SESSION —
#   just e2e-visual-shared visual/pane-grid-width.sh

CLIENT_LOG="${SCRIBE_CLIENT_LOG:-/output/client.log}"
POLL_TICKS="${POLL_TICKS:-20}"

CELL_HEIGHT_PX="${CELL_HEIGHT_PX:-19}"
PROBE_ROW="${PROBE_ROW:-6}"
PROBE_BAND_ROWS=2
PROBE_BAND_H=$(( PROBE_BAND_ROWS * CELL_HEIGHT_PX ))
PROBE_PROMPT_ROW=$(( PROBE_ROW + PROBE_BAND_ROWS + 2 ))

WID=""
GRID_X=0
GRID_Y=0
GRID_W=0

fail() {
    echo "FAIL: $1" >&2
    echo "--- published grid sizes ---" >&2
    grep -o "published a pane's grid size.*" "$CLIENT_LOG" | tail -10 >&2 || true
    echo "--- screenshots in /output: pane-grid-*.png ---" >&2
    exit 1
}

focus() {
    WID=$(find_window)
    [ -n "$WID" ] || fail "no Scribe window found"
    xdotool windowactivate --sync "$WID" 2>/dev/null \
        || xdotool windowfocus --sync "$WID" 2>/dev/null || true
    xdotool windowraise "$WID" 2>/dev/null || true
    sleep 0.3
}

# The client window itself, not a root crop at the WM-reported origin: under
# openbox that origin is the frame's, so the crop slid down by its title bar.
capture_window() {
    focus
    sleep 0.4
    import -window "$WID" +repage "$1"
}

# Rows of the probe line's cropped two-row band that hold any ink.
#
# Threshold to a 0/1 ink mask FIRST, then collapse each row to its mean and keep
# the rows above a small floor: a single wrapped character is ~0.7% of a row, so
# the floor sits well under that and well over the zero a clean row reads.
probe_rows() {
    local image="$1" value
    value=$(convert "$image" \
        -crop "${GRID_W}x${PROBE_BAND_H}+${GRID_X}+$(( GRID_Y + (PROBE_ROW - 1) * CELL_HEIGHT_PX ))" \
        +repage -colorspace Gray -threshold 35% \
        -resize "1x!" -threshold 0.2% -format "%[fx:mean*h]" info:)
    printf '%s' "${value%.*}"
}

# Columns from the grid's left edge to the right end of the probe line's ink.
probe_ink_right() {
    convert "$1" \
        -crop "${GRID_W}x${CELL_HEIGHT_PX}+${GRID_X}+$(( GRID_Y + (PROBE_ROW - 1) * CELL_HEIGHT_PX ))" \
        +repage -colorspace Gray -threshold 35% -trim -format '%[fx:page.x+w]' info:
}

# Paint `$1` copies of '#' on an otherwise clean screen and count only the
# probe's own two-row band. The cursor is hidden before and after clear; the
# probe starts below the top row, and the shell prompt is moved below the crop.
render_line_rows() {
    local count="$1" tag="$2" rows
    local probe_line=$(( PROBE_ROW - 1 ))
    local prompt_line=$(( PROBE_PROMPT_ROW - 1 ))
    scribe-test send "$SESSION" \
        "tput civis; clear; tput civis; tput cup $probe_line 0; printf '%.0s#' \$(seq 1 $count); tput cup $prompt_line 0\n"
    scribe-test wait-idle "$SESSION" --ms 800
    capture_window "/output/pane-grid-${tag}.png"
    rows=$(probe_rows "/output/pane-grid-${tag}.png")
    printf '%s' "$rows"
}

# ── Phase 0: the published width, and the PTY that got it ─────────
# The client log is ANSI-coloured and tracing wraps every FIELD NAME in escapes,
# so the bytes are `ESC[3mcols ESC[0m ESC[2m= ESC[0m 119` and a literal `cols=`
# never matches. Message text is uncoloured, which is why the plain-prose greps
# elsewhere in this suite work; field lookups have to strip the escapes first.
# The rect is the last painted one, so a size published before the first frame
# carries zeros. Changing the row count makes the client publish again.
COLS=""
NUDGED=0
for _ in $(seq 1 "$POLL_TICKS"); do
    read -r COLS GRID_X GRID_Y GRID_W <<<"$(sed 's/\x1b\[[0-9;]*m//g' "$CLIENT_LOG" \
        | sed -nE "s/.*published a pane's grid size.* cols=([0-9]+) .* grid_x=([0-9]+)[0-9.]* grid_y=([0-9]+)[0-9.]* grid_w=([0-9]+).*/\1 \2 \3 \4/p" \
        | tail -1)"
    [ "${GRID_W:-0}" -gt 0 ] && break
    if [ -n "$COLS" ] && [ "$NUDGED" -eq 0 ]; then
        focus
        eval "$(xdotool getwindowgeometry --shell "$WID")"
        xdotool windowsize --sync "$WID" "$WIDTH" "$(( HEIGHT - 3 * CELL_HEIGHT_PX ))"
        NUDGED=1
    fi
    sleep 0.5
done
[ -n "$COLS" ] || fail "PHASE 0: the client never published a pane grid size"
[ "${GRID_W:-0}" -gt 0 ] || fail "PHASE 0: the client never published a painted grid rect"
# The fallback grid is COLUMNS (120) cells wide at the nominal metrics and must
# never reach the server; a real measurement lands a column or two under it.
echo "PHASE 0: the client published cols=$COLS"

PTY_COLS_OK=0
for _ in $(seq 1 5); do
    scribe-test send "$SESSION" 'printf "PTY_COLS=%s.\n" "$(tput cols)"\n'
    if scribe-test wait-output "$SESSION" "PTY_COLS=${COLS}." --timeout 5000 \
        >/dev/null 2>&1; then
        PTY_COLS_OK=1
        break
    fi
    sleep 0.5
done
[ "$PTY_COLS_OK" -eq 1 ] \
    || fail "PHASE 0: the client published cols=$COLS but the PTY does not report it"
echo "PHASE 0 PASS: the PTY runs at the published $COLS columns"

# ── Phase 1: N-1 and N characters each fit on one row ─────────────
ROWS_SHORT=$(render_line_rows "$(( COLS - 1 ))" "short")
ROWS_EXACT=$(render_line_rows "$COLS" "exact")
echo "PHASE 1: $(( COLS - 1 )) chars -> $ROWS_SHORT ink row(s); $COLS chars -> $ROWS_EXACT"
[ "$ROWS_SHORT" -gt 0 ] && [ "$ROWS_SHORT" = "$ROWS_EXACT" ] \
    || fail "PHASE 1: a line of exactly $COLS characters painted $ROWS_EXACT ink rows where $(( COLS - 1 )) painted $ROWS_SHORT — the client publishes more columns than it renders"
RIGHT_SHORT=$(probe_ink_right /output/pane-grid-short.png)
RIGHT_EXACT=$(probe_ink_right /output/pane-grid-exact.png)
echo "PHASE 1: ink ends at ${RIGHT_SHORT}px and ${RIGHT_EXACT}px of ${GRID_W}px"
[ "$(( 4 * (RIGHT_EXACT - RIGHT_SHORT) * (COLS - 1) ))" -ge "$(( 3 * RIGHT_SHORT ))" ] \
    || fail "PHASE 1: character $COLS added $(( RIGHT_EXACT - RIGHT_SHORT ))px of ink, under three quarters of a cell — the client publishes more columns than it renders"
echo "PHASE 1 PASS: a $COLS-character line occupies exactly one rendered row, all of it painted"

# ── Phase 2: N+1 characters must wrap (the detector works) ────────
ROWS_OVER=$(render_line_rows "$(( COLS + 1 ))" "over")
echo "PHASE 2: $(( COLS + 1 )) chars -> $ROWS_OVER ink row(s)"
[ "$ROWS_OVER" -gt "$ROWS_EXACT" ] \
    || fail "PHASE 2: a line of $(( COLS + 1 )) characters painted $ROWS_OVER rows, the same as $COLS — the ink-row measurement cannot see a wrap, so phase 1 proved nothing"
echo "PHASE 2 PASS: one character past the published width wraps, as it must"

echo ""
echo "PASS: the published pane width is the painted pane width"
