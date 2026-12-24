#!/bin/bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe e2e container (use just e2e-visual-window-manager)." >&2; exit 99; }
# e2e-timeout: 300
# Visual + scripted E2E: the command palette's window manager.
# @lat: [[test#Test Harness#Visual E2E Tests#Window manager]]
#
# Every row is reached the way a user reaches it: Ctrl+Shift+P, the "Window
# manager" row, then Enter on a window. Each outcome is asserted on the real
# wire or the real X server, never on the list's own pixels alone.
#
# Phases:
#   1. a window another Scribe process shows is raised through the server;
#   2. a window nobody shows (its client went away) is opened here and its
#      session attached;
#   3. a window this process shows is raised directly;
#   4. a window only another device is attached to, in a shared mode, is joined;
#   5. a window another device controls exclusively is taken over.
#
# Phases 1-3 are real end to end. A second machine is the one thing a container
# cannot supply, so phases 4 and 5 inject the `WindowList` reply the server
# would send for a remote-held window; the claim the client then makes is
# asserted as the `Hello` it really put on the wire.
#
# Requires: visual container with SCRIBE_SHARE_TAP=1. Remote control stays off,
# which proves the manager asks for the window list on its own.
set -euo pipefail

# shellcheck source=tests/e2e/visual/relaunch-common.bash
. /tests/visual/relaunch-common.bash

CONTROL="${SHARE_TAP_CONTROL:?the entrypoint must export SHARE_TAP_CONTROL}"
SESSION="${SESSION:?the entrypoint must export a created SESSION}"
REMOTE_SHARED=11111111-2222-4333-8444-555555555555
REMOTE_EXCLUSIVE=66666666-7777-4888-8999-aaaaaaaaaaaa

# Count recorded frames of `type` in `dir` whose fields equal every key=value
# pair. A value that parses as JSON is compared as JSON.
count_where() {
    python3 - "$RECORD" "$@" <<'PY'
import json, sys

path, direction, wanted = sys.argv[1:4]


def norm(value):
    try:
        return json.loads(value)
    except ValueError:
        return value


pairs = [(k, norm(v)) for k, v in (p.split("=", 1) for p in sys.argv[4:])]
total = 0
try:
    handle = open(path)
except OSError:
    print(0)
    raise SystemExit
with handle:
    for line in handle:
        try:
            row = json.loads(line)
        except ValueError:
            continue
        message = row.get("message", {})
        if row.get("dir") != direction or message.get("type") != wanted:
            continue
        if all(message.get(key) == value for key, value in pairs):
            total += 1
print(total)
PY
}

wait_for_frame() {
    local baseline="$1" timeout_secs="$2"
    shift 2
    local deadline=$((SECONDS + timeout_secs))
    while [ "$SECONDS" -lt "$deadline" ]; do
        [ "$(count_where "$@")" -gt "$baseline" ] && return 0
        sleep 0.2
    done
    return 1
}

# The server's latest answer for one window, as "connected session_count".
listed_window() {
    python3 - "$RECORD" "$1" <<'PY'
import json, sys

found = None
with open(sys.argv[1]) as handle:
    for line in handle:
        try:
            row = json.loads(line)
        except ValueError:
            continue
        message = row.get("message", {})
        if row.get("dir") == "server" and message.get("type") == "WindowList":
            found = message["windows"]
for window in found or []:
    if window["window_id"] == sys.argv[2]:
        print(str(window["connected"]).lower(), window["session_count"])
        raise SystemExit
raise SystemExit(1)
PY
}

type_text() {
    xdotool type --clearmodifiers --delay 30 "$1"
    sleep 0.4
}

shot() {
    sleep 0.3
    scrot -o "$1"
    echo "captured $1"
}

assert_pixels_changed() {
    local diff
    diff=$(compare -metric AE "$1" "$2" null: 2>&1 || true)
    [ "${diff%% *}" != "0" ] || fail "$3 painted nothing"
}

# Open the palette in X window `$1` and turn it to the window manager.
open_manager() {
    local opened
    opened=$(count_log "$CLIENT_LOG" "opened the window manager")
    focus_window "$1"
    send_keys ctrl+shift+p
    type_text "window manager"
    send_keys Return
    wait_for_log_growth "$CLIENT_LOG" "opened the window manager" "$opened" 10 \
        || fail "the palette row did not open the window manager"
}

# Replace the open manager's list with `$1`, straight after a real poll so the
# next one, two seconds later, cannot overwrite it before the row is confirmed.
# The query is typed first for the same reason: it leaves only the screenshot
# and Enter inside that window.
inject_window_list() {
    local polls
    type_text "$2"
    polls=$(count_frames server WindowList)
    wait_for_window_lists "$polls" 10 || fail "the open manager stopped polling"
    scribe-test share-inject --control "$CONTROL" "$1"
}

keys_sent() { count_where client KeyInput; }

sleep 1.0
window_count_is 1 || fail "expected exactly one entrypoint Scribe window"
FIRST=$(scribe_windows | head -1)
DAEMON_WINDOW=$(scribe-test daemon window-id)
KEYS_BEFORE=$(keys_sent)
focus_window "$FIRST"
shot /output/wm-00-before.png

# ── Phase 1: a window another Scribe process shows ────────────────
# The harness daemon is a second local client holding its own window, which is
# what a restored window in its own process looks like to this one.
open_manager "$FIRST"
shot /output/wm-01-manager.png
assert_pixels_changed /output/wm-00-before.png /output/wm-01-manager.png "the window manager"
[ "$(listed_window "$DAEMON_WINDOW")" = "true 1" ] \
    || fail "PHASE 1: the server did not list the daemon's window as connected"
RAISES=$(count_where client DispatchAction "window_id=\"$DAEMON_WINDOW\"")
ACKS=$(count_where server ActionDispatched "window_id=\"$DAEMON_WINDOW\"")
# The manager opens on the first window that is not the one asking.
send_keys Return
wait_for_frame "$RAISES" 10 client DispatchAction "window_id=\"$DAEMON_WINDOW\"" \
    || fail "PHASE 1: Enter sent no focus for the other process's window"
wait_for_frame "$ACKS" 10 server ActionDispatched "window_id=\"$DAEMON_WINDOW\"" \
    || fail "PHASE 1: the server did not route the focus"
wait_for_log_growth "$CLIENT_LOG" "window manager raised a window in another process" 0 10 \
    || fail "PHASE 1: the client never saw the focus acknowledged"
window_count_is 1 || fail "PHASE 1: raising a window opened another one"
echo "PHASE 1 PASS: a window in another process was raised through the server"

# ── Phase 2: a window nobody shows ────────────────────────────────
# Stopping the daemon leaves its window's session running with no client: the
# state a remotely created window is left in once that device disconnects.
scribe-test daemon stop >/dev/null 2>&1 || true
sleep 1.0
CLAIMS=$(count_where client Hello "window_id=\"$DAEMON_WINDOW\"" join_window=true takeover=false)
ATTACHED=$(count_where client AttachSessions "session_ids=[\"$SESSION\"]")
OPENED=$(count_log "$CLIENT_LOG" "window manager opened a window")
open_manager "$FIRST"
shot /output/wm-02-background.png
[ "$(listed_window "$DAEMON_WINDOW")" = "false 1" ] \
    || fail "PHASE 2: the server did not list the daemon's window as unattached"
send_keys Return
wait_for_frame "$CLAIMS" 15 client Hello "window_id=\"$DAEMON_WINDOW\"" join_window=true takeover=false \
    || fail "PHASE 2: Enter did not claim the background window"
wait_for_frame "$ATTACHED" 15 client AttachSessions "session_ids=[\"$SESSION\"]" \
    || fail "PHASE 2: the opened window never attached the background session"
wait_for_log_growth "$CLIENT_LOG" "window manager opened a window" "$OPENED" 10 \
    || fail "PHASE 2: the client did not record opening the window"
wait_until 15 window_count_is 2 || fail "PHASE 2: the background window never mapped"
SECOND=$(scribe_windows | grep -vx "$FIRST" | head -1)
shot /output/wm-02-opened.png
echo "PHASE 2 PASS: a background window opened here with its session attached"

# ── Phase 3: a window this process shows ──────────────────────────
RAISED=$(count_log "$CLIENT_LOG" "window manager raised a window")
open_manager "$SECOND"
shot /output/wm-03-two-open.png
send_keys Return
wait_for_log_growth "$CLIENT_LOG" "window manager raised a window" "$RAISED" 10 \
    || fail "PHASE 3: Enter did not raise the sibling window"
wait_until 10 window_is_active "$FIRST" || fail "PHASE 3: the sibling window was not activated"
window_count_is 2 || fail "PHASE 3: switching opened another window"
echo "PHASE 3 PASS: a sibling window was raised without a round trip"

# ── Phase 4: a window only another device is attached to ──────────
# Injection reaches the connection that sent `Hello` last, which is the window
# phase 2 opened.
CLAIMS=$(count_where client Hello "window_id=\"$REMOTE_SHARED\"" join_window=true takeover=false)
open_manager "$SECOND"
inject_window_list "$(tr -d '\n' <<JSON
{"type":"WindowList","windows":[
 {"window_id":"$REMOTE_SHARED","session_count":2,"connected":true,
  "workspace_names":["landing","route"],"controller":null,
  "participants":[{"device_name":"laptop-2"}],"mode":"free_for_all","participant_count":1}]}
JSON
)" "laptop"
shot /output/wm-04-remote-shared.png
send_keys Return
wait_for_frame "$CLAIMS" 15 client Hello "window_id=\"$REMOTE_SHARED\"" join_window=true takeover=false \
    || fail "PHASE 4: Enter did not join the remote window without a takeover"
wait_until 15 window_count_is 3 || fail "PHASE 4: the joined window never mapped"
THIRD=$(scribe_windows | grep -vx "$FIRST" | grep -vx "$SECOND" | head -1)
echo "PHASE 4 PASS: a shared remote window was joined, displacing nobody"

# ── Phase 5: a window another device controls exclusively ─────────
CLAIMS=$(count_where client Hello "window_id=\"$REMOTE_EXCLUSIVE\"" takeover=true)
open_manager "$THIRD"
inject_window_list "$(tr -d '\n' <<JSON
{"type":"WindowList","windows":[
 {"window_id":"$REMOTE_EXCLUSIVE","session_count":1,"connected":true,
  "workspace_names":["deploy"],"controller":{"device_name":"desk-mini"},
  "participants":[{"device_name":"desk-mini"}],"mode":"single_controller","participant_count":1}]}
JSON
)" "desk-mini"
shot /output/wm-05-remote-exclusive.png
send_keys Return
wait_for_frame "$CLAIMS" 15 client Hello "window_id=\"$REMOTE_EXCLUSIVE\"" takeover=true \
    || fail "PHASE 5: Enter did not take the exclusive window over"
echo "PHASE 5 PASS: an exclusively controlled window was taken over on the wire"

[ "$(keys_sent)" -eq "$KEYS_BEFORE" ] || fail "window manager keystrokes leaked into a PTY"

echo ""
echo "PASS: window manager"
echo "  Inspect screenshots in test-output/:"
echo "    wm-01-manager.png           : this window and one in another process"
echo "    wm-02-background.png        : the same window once nobody shows it"
echo "    wm-02-opened.png            : that window opened here"
echo "    wm-03-two-open.png          : two windows of this process"
echo "    wm-04-remote-shared.png     : a window only laptop-2 has open"
echo "    wm-05-remote-exclusive.png  : a window desk-mini controls"
