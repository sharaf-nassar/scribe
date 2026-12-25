#!/bin/bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe e2e container (use just e2e-visual-remote-window-close)." >&2; exit 99; }
# e2e-timeout: 300
# e2e-env: SCRIBE_SHARE_TAP=1
# e2e-env: SCRIBE_KEYRING=1
# e2e-env: SCRIBE_SEED_LAN_IFACE=1
# e2e-config: remote-desktop-config.toml
# e2e-docker: --cap-add NET_ADMIN
# Visual + scripted E2E: what a remote desktop is told, and is left with, when
# the owning machine's view of a window they share goes away.
# @lat: [[test#Test Harness#Visual E2E Tests#Remote desktops told of a closing]]
#
# A second real desktop creates a window on this machine, which opens it too
# (see remote-desktop-common.bash for the rig). Then, on the owning machine:
#
#   1. its client is killed: the remote user keeps the window, is shown a
#      notice, and goes on typing into the same shell;
#   2. it comes back: its restored window is the remote's window again, not an
#      empty one beside it;
#   3. it quits Scribe: the remote window freezes under a banner that says the
#      owner closed the window, and Enter brings the same shell back;
#   4. it opens the window again and kills it: the remote window stays up under
#      a banner that says so, and Enter closes it.
set -euo pipefail

# shellcheck source=tests/e2e/visual/relaunch-common.bash
. /tests/visual/relaunch-common.bash
# shellcheck source=tests/e2e/visual/window-manager-common.bash
. /tests/visual/window-manager-common.bash
# shellcheck source=tests/e2e/visual/remote-desktop-common.bash
. /tests/visual/remote-desktop-common.bash

WINDOW_ID=33333333-4444-4555-8666-777777777777

# What the other desktop was told, as counts of its log lines.
displaced() { count_log "$REMOTE_LOG" "window taken over by another controller"; }
wait_for_remote_log() { wait_for_log_growth "$REMOTE_LOG" "$1" "$2" "${3:-15}"; }

# The log carries colour codes between a field's name and value.
strip_colours() { sed -u 's/\x1b\[[0-9;]*m//g'; }

no_local_client() { [ -z "$(local_client_pids)" ]; }

FROZEN_MARKER=/tmp/frozen-marker

# Type a command at the remote window and run it with Ctrl+J, which a shell
# takes for Enter. Enter itself is the banner's one action, so it cannot say
# whether a window under a banner still reaches the shell.
type_marker_command() {
    rm -f "$FROZEN_MARKER"
    focus_remote
    on_remote xdotool type --clearmodifiers --delay 20 "touch $FROZEN_MARKER"
    on_remote xdotool key --clearmodifiers ctrl+j
}

assert_remote_frozen() {
    type_marker_command
    sleep 2.0
    [ ! -e "$FROZEN_MARKER" ] || fail "$1: a frozen remote window still reached the shell"
}

# How many bright pixels a 400-pixel-wide band of the remote window holds: at
# its foot, where a share notice is hung, or across its middle, where the
# banner is. Both are bare terminal ground otherwise, since this test never
# fills the screen, and the banner's backdrop dims all the text but its own. So
# only the notice or the banner itself puts bright pixels there, which a
# whole-window comparison could not say: a cursor blink satisfies that one.
bright_in() {
    local shot="$1" band="$2" x y
    eval "$(on_remote xdotool getwindowgeometry --shell "$(remote_windows | head -1)")"
    x=$((X + WIDTH / 2 - 200))
    case "$band" in
        foot) y=$((Y + HEIGHT - 120)) ;;
        middle) y=$((Y + HEIGHT / 2 - 60)) ;;
    esac
    convert "$shot" -crop "400x80+$x+$y" +repage -colorspace Gray -threshold 60% \
        -format '%[fx:round(mean*w*h)]' info:
}

# Screenshot the remote window as `$1` once text shows in its `$2` band.
wait_for_text_in() {
    local shot="$1" band="$2" what="$3" bright=0
    for _ in 1 2 3 4 5 6 7 8; do
        remote_shot "$shot"
        bright=$(bright_in "$shot" "$band")
        [ "$bright" -ge 150 ] && return 0
    done
    fail "$what did not appear: $bright bright pixels in the $band of $shot"
}

assert_no_text_in() {
    local bright
    bright=$(bright_in "$1" "$2")
    [ "$bright" -lt 20 ] || fail "$bright bright pixels in the $2 of $1 before anything was shown"
}

start_owner() {
    scribe-client >>"$CLIENT_LOG" 2>&1 &
    disown
}

sleep 1.0
FIRST=$(scribe_windows | head -1)
adopt_window_created_remotely "$WINDOW_ID"
focus_remote
run_on "$REMOTE_DISPLAY" "MARK=same-shell"
same_shell() {
    rm -f /tmp/mark
    run_on "$REMOTE_DISPLAY" 'echo "$MARK" >/tmp/mark'
    wait_until 10 grep -qx same-shell /tmp/mark
}
same_shell || fail "setup: the remote desktop's shell does not answer"
# A restore needs what this machine saved of the window.
wait_until 30 test -f "$RESTORE_DIR/windows/$WINDOW_ID.toml" \
    || fail "setup: the adopted window was not saved"
# What a frozen window must not do, a working one does.
type_marker_command
wait_until 10 test -e "$FROZEN_MARKER" || fail "setup: Ctrl+J runs nothing in the remote shell"
remote_shot /output/close-00-working.png
assert_no_text_in /output/close-00-working.png foot
assert_no_text_in /output/close-00-working.png middle

# ── Phase 1: the owning machine's client dies ─────────────────────
ROSTERS=$(count_log "$REMOTE_LOG" "share roster")
# shellcheck disable=SC2046
kill -9 $(local_client_pids)
wait_until 10 no_local_client || fail "PHASE 1: the owning machine's client would not die"
wait_for_remote_log "share roster" "$ROSTERS" || fail "PHASE 1: the remote was told nothing"
wait_for_text_in /output/close-01-owner-gone.png foot \
    "PHASE 1: the notice that the owning machine left"
[ "$(count_log "$REMOTE_LOG" "share ended")" -eq 0 ] && [ "$(displaced)" -eq 0 ] \
    || fail "PHASE 1: the remote desktop lost the window it created"
same_shell || fail "PHASE 1: the remote desktop can no longer type"
echo "PHASE 1 PASS: the remote desktop kept its window and was told"

# ── Phase 2: and comes back to it ─────────────────────────────────
ROSTERS=$(count_log "$REMOTE_LOG" "share roster")
start_owner
wait_for_remote_log "share roster" "$ROSTERS" 30 \
    || fail "PHASE 2: the owning machine did not come back to the window"
wait_until 20 window_count_is 2 || fail "PHASE 2: $(scribe_windows | wc -l) windows came back, not 2"
sleep 4.0
window_count_is 2 || fail "PHASE 2: an extra window opened beside the restored ones"
same_shell || fail "PHASE 2: the remote desktop lost its shell"
shot /output/close-02-owner-back.png
echo "PHASE 2 PASS: the owning machine is back in the remote desktop's window"

# ── Phase 3: the owning machine quits Scribe ──────────────────────
DISPLACED=$(displaced)
remote_shot /output/close-03a-before-quit.png
assert_no_text_in /output/close-03a-before-quit.png middle
focus_window "$(scribe_windows | head -1)"
send_keys ctrl+shift+d
send_keys Tab
send_keys Return
wait_until 15 no_local_client || fail "PHASE 3: the owning machine did not quit"
wait_for_remote_log "window taken over by another controller" "$DISPLACED" \
    || fail "PHASE 3: the remote desktop was not told it lost the window"
strip_colours <"$REMOTE_LOG" | grep "share ended" | grep -q "reason=OwnerClosed" \
    || fail "PHASE 3: the remote desktop was not told why"
wait_for_text_in /output/close-03b-ended.png middle "PHASE 3: the banner"
assert_remote_frozen "PHASE 3"
WELCOMES=$(count_log "$REMOTE_LOG" "adopted window")
on_remote send_keys Return
# At once, not when something else next has to be sent.
wait_for_remote_log "adopted window" "$WELCOMES" 10 || fail "PHASE 3: Enter did not claim the window"
sleep 2.0
same_shell || fail "PHASE 3: the reopened window is not the same shell"
[ ! -e "$FROZEN_MARKER" ] || fail "PHASE 3: what was typed at the banner ran after the reclaim"
remote_shot /output/close-03c-reopened.png
assert_no_text_in /output/close-03c-reopened.png middle
echo "PHASE 3 PASS: told why, and one Enter brought the same shell back"

# ── Phase 4: the owning machine kills the window ──────────────────
ROSTERS=$(count_log "$REMOTE_LOG" "share roster")
CLAIMS=$(count_where client Hello "window_id=\"$WINDOW_ID\"")
start_owner
wait_for_frame "$CLAIMS" 30 client Hello "window_id=\"$WINDOW_ID\"" \
    || fail "PHASE 4: the owning machine did not open the window again"
wait_for_remote_log "share roster" "$ROSTERS" 30 || fail "PHASE 4: it joined no share"
wait_until 20 window_count_is 2 || fail "PHASE 4: $(scribe_windows | wc -l) windows came back, not 2"
sleep 3.0
SHARED=""
for candidate in $(scribe_windows); do
    focus_window "$candidate"
    eval "$(xdotool getwindowgeometry --shell "$candidate")"
    xdotool mousemove "$((X + WIDTH / 2))" "$((Y + HEIGHT / 2))" click 1
    rm -f /tmp/mark
    run_on "$DISPLAY" 'echo "$MARK" >/tmp/mark'
    if wait_until 5 grep -qx same-shell /tmp/mark; then SHARED="$candidate"; break; fi
done
[ -n "$SHARED" ] || fail "PHASE 4: neither window here shows the remote desktop's shell"
DISPLACED=$(displaced)
send_keys ctrl+shift+d
send_keys Tab
send_keys Tab
send_keys Return
wait_for_frame 0 15 client CloseWindow "window_id=\"$WINDOW_ID\"" \
    || fail "PHASE 4: Kill Window did not leave for the shared window"
wait_for_remote_log "window taken over by another controller" "$DISPLACED" \
    || fail "PHASE 4: the remote desktop was not told it lost the window"
strip_colours <"$REMOTE_LOG" | grep "share ended" | tail -1 | grep -q "reason=WindowClosed" \
    || fail "PHASE 4: the remote desktop was not told the window was closed"
sleep 2.0
remote_window_count_is 1 || fail "PHASE 4: the remote window vanished instead of saying why"
wait_for_text_in /output/close-04-gone.png middle "PHASE 4: the banner"
focus_remote
on_remote send_keys Return
wait_until 10 remote_window_count_is 0 || fail "PHASE 4: Enter did not close the remote window"
echo "PHASE 4 PASS: told the window was closed, and one Enter dismissed it"

echo ""
echo "PASS: a remote desktop is told what became of its window"
echo "  Inspect screenshots in test-output/:"
echo "    close-01-owner-gone.png : still working, with the notice"
echo "    close-03b-ended.png     : the banner after the owning machine quit"
echo "    close-04-gone.png       : the banner after it killed the window"
