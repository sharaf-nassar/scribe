#!/usr/bin/env bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo 'Run with just e2e-visual settings-singleton.sh' >&2; exit 99; }
# e2e-timeout: 120
# e2e-env: SCRIBE_VISUAL_APP=settings
# The standalone settings window (`scribe-client --settings`) serves its own
# singleton socket.
#
# The sending half of `settings.sock` always worked: a second launch wrote a
# focus command and exited, and the server wrote a quit. Nothing read either,
# so the second launch raised nothing and the window outlived the app. This
# drives the real process from outside:
#
#   1. a second `--settings` launch exits at once, opens no second window, and
#      the first window comes back over the launcher rectangle it was given;
#   2. the quit frame the server sends closes the window and ends the process,
#      and the geometry the window had is on disk afterwards;
#   3. the next launch opens at that saved size;
#   4. a close the window manager asks for saves the geometry as well.
#
# Placement is measured, not screenshotted, for the reason settings-anchor.sh
# gives: X11 creation bounds are a hint, so only where the window landed counts.
set -uo pipefail

fail() {
    printf 'FAIL: %s\n' "$1" >&2
    exit 1
}

settings_windows() {
    xdotool search --onlyvisible --name '^Scribe Settings$' 2>/dev/null
}

wait_for_settings_window() {
    local win=""
    for _ in $(seq 1 60); do
        win=$(settings_windows | head -1)
        [ -n "$win" ] && break
        sleep 0.5
    done
    printf '%s' "$win"
}

SETTINGS_LOG="${SCRIBE_SETTINGS_LOG:-/output/settings.log}"
FIRST_PID="${SCRIBE_SETTINGS_PID:?the settings rig exports this pid}"
SOCKET="/run/user/$(id -u)/scribe/settings.sock"
STATE_FILE="${XDG_STATE_HOME:?}/scribe/settings_state.toml"

WIN=$(wait_for_settings_window)
[ -n "$WIN" ] || fail "no settings window found"
[ -S "$SOCKET" ] || fail "the settings window did not bind $SOCKET"
sleep 1

# ── 1. A second launch focuses the first window and exits ─────────────
# Park the window in a corner first, so "came back over the launcher" and
# "stayed where it was" cannot look alike.
xdotool windowmove "$WIN" 20 20
sleep 1
ANCHOR_X=700 ANCHOR_Y=260 ANCHOR_W=1000 ANCHOR_H=700
ANCHOR_CX=$(( ANCHOR_X + ANCHOR_W / 2 ))
ANCHOR_CY=$(( ANCHOR_Y + ANCHOR_H / 2 ))

SCRIBE_SETTINGS_ANCHOR="$ANCHOR_X,$ANCHOR_Y,$ANCHOR_W,$ANCHOR_H" \
    timeout 15 scribe-client --settings >/output/settings-second.log 2>&1
SECOND_STATUS=$?
[ "$SECOND_STATUS" -eq 0 ] || fail "the second launch exited $SECOND_STATUS instead of handing off"
grep -q "already running" /output/settings-second.log \
    || fail "the second launch did not report an existing window"

FOCUSED=0
for _ in $(seq 1 40); do
    if grep -q "focused the settings window for a second launch" "$SETTINGS_LOG"; then
        FOCUSED=1
        break
    fi
    sleep 0.25
done
[ "$FOCUSED" -eq 1 ] || fail "the first window never acted on the focus command"
sleep 2

COUNT=$(settings_windows | wc -l)
[ "$COUNT" -eq 1 ] || fail "expected one settings window after the second launch, found $COUNT"
kill -0 "$FIRST_PID" 2>/dev/null || fail "the first settings process exited on a focus command"

eval "$(xdotool getwindowgeometry --shell "$WIN" | sed 's/^/SET_/')"
SET_CX=$(( SET_X + SET_WIDTH / 2 ))
SET_CY=$(( SET_Y + SET_HEIGHT / 2 ))
DX=$(( SET_CX > ANCHOR_CX ? SET_CX - ANCHOR_CX : ANCHOR_CX - SET_CX ))
DY=$(( SET_CY > ANCHOR_CY ? SET_CY - ANCHOR_CY : ANCHOR_CY - SET_CY ))
echo "after second launch: ${SET_WIDTH}x${SET_HEIGHT} at ${SET_X},${SET_Y}, centre offset ${DX},${DY}"
scrot -o /output/singleton-01-focused.png
[ "$DX" -le 60 ] || fail "the window is ${DX}px off the launcher's centre on X"
[ "$DY" -le 60 ] || fail "the window is ${DY}px off the launcher's centre on Y"
echo "PHASE 1 PASS: second launch exited and the first window came to its launcher"

# ── 2. The server's quit frame ends the process and saves the geometry ─
xdotool windowsize "$WIN" 1180 800
sleep 1.5
eval "$(xdotool getwindowgeometry --shell "$WIN" | sed 's/^/BIG_/')"
[ "$BIG_WIDTH" -gt "$SET_WIDTH" ] || fail "the window did not take the resize (${BIG_WIDTH}px wide)"

python3 - "$SOCKET" <<'PY' || fail "could not write the quit frame"
import socket, sys
peer = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
peer.connect(sys.argv[1])
peer.sendall(b'{"cmd":"quit"}\n')
peer.close()
PY

GONE=0
for _ in $(seq 1 40); do
    if ! kill -0 "$FIRST_PID" 2>/dev/null; then
        GONE=1
        break
    fi
    sleep 0.25
done
[ "$GONE" -eq 1 ] || fail "the settings process ignored the quit command"
[ -z "$(settings_windows)" ] || fail "a settings window is still mapped after quit"
[ -f "$STATE_FILE" ] || fail "quit saved no $STATE_FILE"
cat "$STATE_FILE"
SAVED_W=$(sed -n 's/^width = //p' "$STATE_FILE")
SAVED_H=$(sed -n 's/^height = //p' "$STATE_FILE")
[ "$SAVED_W" = "$BIG_WIDTH" ] || fail "saved width $SAVED_W is not the window's $BIG_WIDTH"
[ "$SAVED_H" = "$BIG_HEIGHT" ] || fail "saved height $SAVED_H is not the window's $BIG_HEIGHT"
echo "PHASE 2 PASS: quit ended the process and saved ${SAVED_W}x${SAVED_H}"

# ── 3. The next launch opens at the saved size ────────────────────────
scribe-client --settings >/output/settings-third.log 2>&1 &
THIRD_PID=$!
WIN3=$(wait_for_settings_window)
[ -n "$WIN3" ] || fail "the relaunched settings window never appeared"
sleep 2
eval "$(xdotool getwindowgeometry --shell "$WIN3" | sed 's/^/NEW_/')"
scrot -o /output/singleton-02-relaunched.png
if [ "$NEW_WIDTH" != "$BIG_WIDTH" ] || [ "$NEW_HEIGHT" != "$BIG_HEIGHT" ]; then
    kill "$THIRD_PID" 2>/dev/null
    fail "relaunch opened ${NEW_WIDTH}x${NEW_HEIGHT}, saved ${BIG_WIDTH}x${BIG_HEIGHT}"
fi
echo "PHASE 3 PASS: relaunch opened at the saved ${NEW_WIDTH}x${NEW_HEIGHT}"

# ── 4. A close the window manager asks for saves the geometry too ─────
# Alt+F4 is the window manager's own binding: it sends the window a close
# request, which never passes through the in-window close control.
xdotool windowsize "$WIN3" 1100 760
sleep 1.5
eval "$(xdotool getwindowgeometry --shell "$WIN3" | sed 's/^/WM_/')"
[ "$WM_WIDTH" != "$BIG_WIDTH" ] || fail "the relaunched window did not take the second resize"
xdotool windowactivate --sync "$WIN3" 2>/dev/null || xdotool windowfocus --sync "$WIN3" || true
sleep 0.5
xdotool key --clearmodifiers alt+F4
GONE=0
for _ in $(seq 1 40); do
    if ! kill -0 "$THIRD_PID" 2>/dev/null; then
        GONE=1
        break
    fi
    sleep 0.25
done
if [ "$GONE" -ne 1 ]; then
    kill "$THIRD_PID" 2>/dev/null
    fail "the window manager's close request did not close the settings window"
fi
SAVED_W=$(sed -n 's/^width = //p' "$STATE_FILE")
SAVED_H=$(sed -n 's/^height = //p' "$STATE_FILE")
[ "$SAVED_W" = "$WM_WIDTH" ] || fail "a WM close saved width $SAVED_W, the window was $WM_WIDTH"
[ "$SAVED_H" = "$WM_HEIGHT" ] || fail "a WM close saved height $SAVED_H, the window was $WM_HEIGHT"
echo "PHASE 4 PASS: the window manager's close saved ${SAVED_W}x${SAVED_H}"

echo "PASS: settings singleton focus, quit and saved geometry"
