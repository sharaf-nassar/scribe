#!/bin/bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe e2e container (use just e2e-visual-remote-window-adopt)." >&2; exit 99; }
# e2e-timeout: 300
# e2e-env: SCRIBE_SHARE_TAP=1
# e2e-config: remote-window-adopt-config.toml
# Visual + scripted E2E: a window another device created opens on the owning
# machine by itself.
# @lat: [[test#Test Harness#Visual E2E Tests#Remote-created windows open here]]
#
# A container has no second machine, so the `WindowList` reply that says "only
# laptop-2 has this window open" is injected. Everything the client then does
# is real: the claim it puts on the wire, the real share it joins on the real
# server, the session it attaches, and the snapshot it writes.
#
# Phases:
#   1. a window this machine already shows is left alone;
#   2. a remote-only window is opened, and the window that had the keyboard
#      gets it back;
#   3. with no Scribe window active the opened window keeps the focus it was
#      given, yet takes no keys and reports no pane size;
#   4. the opened window is saved for a cold restart;
#   5. a click in it makes it an ordinary participant.
#
# The wire tap and the seeded config are declared above: remote control on and
# windows shared, so the client polls the window list and may join the window
# it is told about.
set -euo pipefail

# shellcheck source=tests/e2e/visual/relaunch-common.bash
. /tests/visual/relaunch-common.bash
# shellcheck source=tests/e2e/visual/window-manager-common.bash
. /tests/visual/window-manager-common.bash

CONTROL="${SHARE_TAP_CONTROL:?the entrypoint must export SHARE_TAP_CONTROL}"
SESSION="${SESSION:?the entrypoint must export a created SESSION}"
FAKE_REMOTE=11111111-2222-4333-8444-555555555555

joins() { count_where client Hello "window_id=\"$1\"" join_window=true takeover=false; }
adoptions() { count_log "$CLIENT_LOG" "adopted a window another device opened"; }

# Tell the newest window that only laptop-2 has window `$1` open. Each window
# polls on its own clock and a real reply replaces an injected one, so the
# notice is repeated until the client has acted on it.
announce_remote_window() {
    local window="$1" sessions="$2" before
    before=$(adoptions)
    for _ in 1 2 3 4 5 6; do
        scribe-test share-inject --control "$CONTROL" "$(tr -d '\n' <<JSON
{"type":"WindowList","windows":[
 {"window_id":"$window","session_count":$sessions,"connected":true,
  "workspace_names":["landing"],"controller":null,
  "participants":[{"device_name":"laptop-2"}],"mode":"free_for_all","participant_count":1}]}
JSON
)"
        wait_for_log_growth "$CLIENT_LOG" "adopted a window another device opened" "$before" 2 \
            && return 0
    done
    return 1
}

stop_clients() {
    pkill -f 'scribe-client' 2>/dev/null || true
    wait_until 15 window_count_is 0 || fail "a Scribe client did not exit"
    sleep 1.0
}

# ── Setup: give the daemon's window the layout a remote client leaves ──
# A window made from a remote session has a workspace tree on the server,
# reported by the client that made it, and adopting a window with a tree takes
# a different attach path from adopting one without. The daemon reports none,
# so a real client joins its window once to report one, and is then replaced by
# the plain client under test, which is the one that owns the singleton.
sleep 1.0
window_count_is 1 || fail "expected exactly one entrypoint Scribe window"
DAEMON_WINDOW=$(scribe-test daemon window-id)
stop_clients
TREES=$(count_where client ReportWorkspaceTree)
SCRIBE_JOIN_WINDOW="$DAEMON_WINDOW" scribe-client >>"$CLIENT_LOG" 2>&1 &
wait_for_frame "$TREES" 30 client ReportWorkspaceTree \
    || fail "setup: the joining client reported no workspace tree"
sleep 2.0
stop_clients
scribe-client >>"$CLIENT_LOG" 2>&1 &
wait_until 30 window_count_is 1 || fail "setup: the client under test never mapped a window"
sleep 2.0
FIRST=$(scribe_windows | head -1)
focus_window "$FIRST"

# ── Phase 1: a window this machine already shows ──────────────────
# The harness daemon is a local client, so the server's own list never calls
# its window remote. Two polls go by and nothing is opened.
POLLS=$(count_frames server WindowList)
JOINS=$(joins "$DAEMON_WINDOW")
wait_for_window_lists "$POLLS" 10 || fail "PHASE 1: the client is not polling the window list"
wait_for_window_lists "$((POLLS + 1))" 10 || fail "PHASE 1: the client stopped polling"
[ "$(joins "$DAEMON_WINDOW")" -eq "$JOINS" ] || fail "PHASE 1: a locally shown window was claimed"
window_count_is 1 || fail "PHASE 1: a locally shown window was opened again"
echo "PHASE 1 PASS: a window this machine shows was left alone"

# ── Phase 2: a remote-only window opens, and focus goes back ──────
JOINS=$(joins "$FAKE_REMOTE")
shot /output/adopt-00-before.png
announce_remote_window "$FAKE_REMOTE" 1 || fail "PHASE 2: the remote-only window was not opened"
[ "$(joins "$FAKE_REMOTE")" -eq $((JOINS + 1)) ] \
    || fail "PHASE 2: the window was not claimed exactly once as a join"
wait_until 15 window_count_is 2 || fail "PHASE 2: the opened window never mapped"
SECOND=$(scribe_windows | grep -vx "$FIRST" | head -1)
wait_until 10 window_is_active "$FIRST" \
    || fail "PHASE 2: the window that had the keyboard did not get it back"
shot /output/adopt-01-opened.png
# The next real replies no longer list it at all; nothing may open it again.
sleep 5.0
window_count_is 2 || fail "PHASE 2: the same window was opened twice"
[ "$(joins "$FAKE_REMOTE")" -eq $((JOINS + 1)) ] || fail "PHASE 2: the window was claimed twice"
echo "PHASE 2 PASS: the window opened once and the keyboard stayed where it was"

# ── Phase 3: a real shared window, opened with nobody at a Scribe window ──
# The daemon's window has a real session in it. With both windows minimized
# nothing of Scribe's is active, so the opened window keeps the focus the
# window manager gives a new window.
xdotool windowminimize "$FIRST"
xdotool windowminimize "$SECOND"
sleep 1.0
JOINS=$(joins "$DAEMON_WINDOW")
ATTACHED=$(count_where client AttachSessions "session_ids=[\"$SESSION\"]")
RESIZES=$(count_where client Resize "session_id=\"$SESSION\"")
KEYS=$(count_where client KeyInput "session_id=\"$SESSION\"")
announce_remote_window "$DAEMON_WINDOW" 1 || fail "PHASE 3: the shared window was not opened"
wait_for_frame "$JOINS" 15 client Hello "window_id=\"$DAEMON_WINDOW\"" join_window=true takeover=false \
    || fail "PHASE 3: the shared window was not claimed as a join"
wait_for_frame "$ATTACHED" 15 client AttachSessions "session_ids=[\"$SESSION\"]" \
    || fail "PHASE 3: the opened window never attached the shared session"
# The two minimized windows are not visible, so the new one is the only one.
wait_until 15 window_count_is 1 || fail "PHASE 3: the opened window never mapped"
THIRD=$(scribe_windows | head -1)
[ "$THIRD" != "$FIRST" ] && [ "$THIRD" != "$SECOND" ] \
    || fail "PHASE 3: the visible window is not a new one"
wait_until 10 window_is_active "$THIRD" || fail "PHASE 3: the new window was not given focus"
sleep 2.0
xdotool type --clearmodifiers --delay 30 "stray"
sleep 1.0
[ "$(count_where client KeyInput "session_id=\"$SESSION\"")" -eq "$KEYS" ] \
    || fail "PHASE 3: keys typed at a window that opened by itself reached the shared shell"
[ "$(count_where client Resize "session_id=\"$SESSION\"")" -eq "$RESIZES" ] \
    || fail "PHASE 3: a window nobody used reported a pane size into the share"
shot /output/adopt-02-passive.png
echo "PHASE 3 PASS: the opened window took no keys and reported no size"

# ── Phase 4: the opened window is saved for a cold restart ────────
SNAPSHOT="$RESTORE_DIR/windows/$DAEMON_WINDOW.toml"
wait_until 30 test -f "$SNAPSHOT" || fail "PHASE 4: no restore snapshot was written for the window"
grep -q '^\[\[launches\]\]' "$SNAPSHOT" || fail "PHASE 4: the snapshot holds no launch to replay"
grep -qF "$DAEMON_WINDOW" "$RESTORE_DIR/index.toml" \
    || fail "PHASE 4: the restore index does not list the window"
echo "PHASE 4 PASS: the window is in the restore snapshots"

# ── Phase 5: using it makes it an ordinary participant ────────────
eval "$(xdotool getwindowgeometry --shell "$THIRD")"
xdotool mousemove "$((X + WIDTH / 2))" "$((Y + HEIGHT / 2))" click 1
wait_for_frame "$RESIZES" 10 client Resize "session_id=\"$SESSION\"" \
    || fail "PHASE 5: a click did not start the window reporting its pane size"
xdotool type --clearmodifiers --delay 30 "x"
wait_for_frame "$KEYS" 10 client KeyInput "session_id=\"$SESSION\"" \
    || fail "PHASE 5: keys still did not reach the shell after the click"
shot /output/adopt-03-in-use.png
echo "PHASE 5 PASS: a click made the window an ordinary participant"

echo ""
echo "PASS: remote-created windows open on the owning machine"
echo "  Inspect screenshots in test-output/:"
echo "    adopt-01-opened.png   : the opened window, focus back on the first"
echo "    adopt-02-passive.png  : a real shared window opened and left alone"
echo "    adopt-03-in-use.png   : the same window after a click"
