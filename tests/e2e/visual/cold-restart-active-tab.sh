#!/bin/bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe e2e container (use just e2e-func / e2e-visual)." >&2; exit 99; }
# e2e-timeout: 240
# @lat: [[test#Test Harness#Visual E2E Tests#Cold-restart restore drives the real client#A restored region comes back on its active tab]]
# Scripted E2E: a cold restart brings a region with several tabs back on the tab
# it had active, with the keyboard on it.
#
# cold-restart.sh replays one tab per region, and with one tab there is nothing
# to get wrong: whichever tab the replay opens last is the only one. Every
# answer of a replay opens its tab on top of the previous one, so a region with
# three tabs used to come back showing its third, keyboard included, whatever
# the snapshot recorded as active.
#
# The first tab is told apart by its working directory, which a snapshot
# carries and a restored shell starts in; the other two stay in the home
# directory. Nothing else survives a cold restart to read: every PTY is new, so
# a marker typed before the crash is gone from the screen. After the restart
# one command is typed into the window. It writes the directory of the shell
# that ran it to a file and fills that shell's screen with one flat colour,
# which gives the two halves of the claim separately:
#
#   * the file names the first tab's directory — the keyboard is on the tab
#     that was active, not on the one restored last;
#   * the window turns that colour — the tab the keyboard is on is the tab the
#     region shows.
#
# Like cold-restart.sh this restarts the real server, so it runs without the
# wire tap and types through XTEST (`xdotool`, no `--window`).
#
# Requires: visual container (no share tap); xdotool, scrot, ImageMagick.
set -e

. /tests/visual/lib.bash

CLIENT_LOG="${SCRIBE_CLIENT_LOG:-/output/client.log}"
SERVER_LOG="${SCRIBE_SERVER_LOG:-/output/server.log}"
SESSION="${SESSION:?the entrypoint must export a created SESSION}"
STATE_DIR="${XDG_STATE_HOME:?the entrypoint must export XDG_STATE_HOME}/scribe"
RESTORE_DIR="$STATE_DIR/restore"

WORK=/tmp/scribe-crt-active-tab
# A colour no theme paints: 24-bit, so the palette cannot remap it.
FILL='#ff0000'
# Pixels of FILL a filled pane must show. An 80x24 pane is far more than this;
# a window showing some other tab holds none.
FILL_PX_MIN=100000

fail() {
    echo "FAIL: $1" >&2
    echo "--- client log tail ---" >&2
    tail -60 "$CLIENT_LOG" >&2 || true
    echo "--- restore store ---" >&2
    ls -la "$RESTORE_DIR" "$RESTORE_DIR/windows" >&2 2>/dev/null || true
    exit 1
}

count_log() { grep -c "$1" "$CLIENT_LOG" 2>/dev/null || true; }

plain_log() { sed 's/\x1b\[[0-9;]*m//g' "$CLIENT_LOG"; }

wait_for_log_growth() {
    local pattern="$1" baseline="$2" timeout_secs="$3" started
    started=$(date +%s)
    while [ "$(count_log "$pattern")" -le "$baseline" ]; do
        if [ $(( "$(date +%s)" - started )) -ge "$timeout_secs" ]; then
            return 1
        fi
        sleep 0.3
    done
    return 0
}

wait_for_file() {
    local file="$1" timeout_secs="$2" started
    started=$(date +%s)
    until [ -s "$file" ]; do
        if [ $(( "$(date +%s)" - started )) -ge "$timeout_secs" ]; then
            return 1
        fi
        sleep 0.2
    done
    return 0
}

# Type one command line into whichever pane has the keyboard.
type_line() {
    xdotool type --delay 12 --clearmodifiers "$1"
    xdotool key --clearmodifiers Return
    sleep 0.6
}

# Open one more tab and wait until its shell is there to type into.
open_tab() {
    local tabs_before
    tabs_before=$(count_log "opened a new tab")
    send_keys ctrl+shift+t
    wait_for_log_growth "opened a new tab" "$tabs_before" 20 \
        || fail "PHASE 0: ctrl+shift+t never opened a tab"
    sleep 1.0
}

# Pixels of FILL in the client window, read off a whole-screen capture.
fill_pixels() {
    local value
    eval "$(xdotool getwindowgeometry --shell "$(find_window)")"
    value=$(convert "$1" -crop "${WIDTH}x${HEIGHT}+${X}+${Y}" +repage -alpha off \
        -fuzz 2% -fill black +opaque "$FILL" -fill white -opaque "$FILL" \
        -colorspace Gray -threshold 50% -format '%[fx:mean*w*h]' info:)
    printf '%s' "${value%.*}"
}

rm -rf "$WORK"
mkdir -p "$WORK/one"
# What gets typed stays free of quoting: the two commands live in files.
cat >"$WORK/where.sh" <<'EOF'
#!/bin/sh
# $1: file to name this shell's directory in. Atomic, so a reader never sees
# half a path.
printf '%s\n' "$PWD" >"$1.tmp" && mv "$1.tmp" "$1"
EOF
cat >"$WORK/fill.sh" <<'EOF'
#!/bin/sh
/bin/sh "$(dirname "$0")/where.sh" "$1"
printf '\033[48;2;255;0;0m\033[2J\033[H'
EOF
chmod +x "$WORK/where.sh" "$WORK/fill.sh"

# ── Phase 0: three tabs in one region, the FIRST one active ───────
# Same preamble as cold-restart.sh: close the entrypoint's client for real,
# release the daemon's session, and let a fresh client adopt it as its tab.
sleep 1.0
focus
send_keys ctrl+shift+d
send_keys Tab
send_keys Tab
send_keys Return
wait_for_client_exit 20 || fail "PHASE 0: the original client did not close"
scribe-test daemon stop >/dev/null 2>&1 || true
sleep 1.0
launch_client
focus
type_line "cd $WORK/one"
open_tab
open_tab
# The last tab opened is the one shown. Go back to the first, and prove the
# keyboard followed before anything is saved.
send_keys alt+1
type_line "sh $WORK/where.sh $WORK/before"
wait_for_file "$WORK/before" 10 || fail "PHASE 0: nothing typed after alt+1 reached a shell"
[ "$(cat "$WORK/before")" = "$WORK/one" ] \
    || fail "PHASE 0: alt+1 left the keyboard in $(cat "$WORK/before"), not in the first tab"
shot /output/00-three-tabs-first-active.png
echo "PHASE 0 PASS: three tabs in one region, the first one active"

# ── Phase 1: the snapshot records all three, and which is active ──
# Debounced, and the first tab's directory reaches the snapshot through the
# server, so poll for the complete record rather than sleeping a guess.
#
# The first tab's launch is the one its tab entry names; it alone may carry
# the marker directory, or the last phase could not tell the tabs apart.
first_tab_is_marked() {
    local first
    first=$(sed -n 's/^focused_launch_id = "\(.*\)"$/\1/p' "$1" | head -1)
    [ -n "$first" ] \
        && grep -A1 "^launch_id = \"$first\"$" "$1" | grep -q "^cwd = \"$WORK/one\"$" \
        && [ "$(grep -c "^cwd = \"$WORK/one\"$" "$1")" -eq 1 ]
}
SNAPSHOT_FILE=""
started=$(date +%s)
while true; do
    SNAPSHOT_FILE=$(find "$RESTORE_DIR/windows" -maxdepth 1 -name '*.toml' 2>/dev/null | head -1)
    if [ -n "$SNAPSHOT_FILE" ] \
        && [ "$(grep -c '^\[\[launches\]\]' "$SNAPSHOT_FILE" || true)" -eq 3 ] \
        && [ "$(grep -c '^\[\[workspaces.tabs\]\]' "$SNAPSHOT_FILE" || true)" -eq 3 ] \
        && first_tab_is_marked "$SNAPSHOT_FILE" \
        && grep -q '^active_tab_index = 0$' "$SNAPSHOT_FILE"; then
        break
    fi
    if [ $(( "$(date +%s)" - started )) -ge 30 ]; then
        [ -n "$SNAPSHOT_FILE" ] && cp "$SNAPSHOT_FILE" /output/snapshot-incomplete.toml
        fail "PHASE 1: no snapshot with three tabs, the first in $WORK/one, and active_tab_index = 0"
    fi
    sleep 0.5
done
SNAPSHOTS=$(find "$RESTORE_DIR/windows" -maxdepth 1 -name '*.toml' | wc -l)
[ "$SNAPSHOTS" -eq 1 ] || fail "PHASE 1: expected exactly one window snapshot, found $SNAPSHOTS"
WORKSPACES=$(grep -c '^\[\[workspaces\]\]' "$SNAPSHOT_FILE" || true)
[ "$WORKSPACES" -eq 1 ] \
    || fail "PHASE 1: the snapshot recorded $WORKSPACES workspaces, expected one region"
cp "$SNAPSHOT_FILE" /output/snapshot.toml
echo "PHASE 1 PASS: one region, three tabs, the first marked by its directory and recorded active"

# ── Phase 2: crash the client, cold-restart the server ────────────
# As in cold-restart.sh: SIGKILL so nothing tidies the snapshot away, and a
# real server restart so the relaunch meets an empty SessionList.
pkill -KILL -f 'scribe-client' || true
wait_for_client_exit 15 || fail "PHASE 2: the client survived SIGKILL"
[ -f "$RESTORE_DIR/index.toml" ] || fail "PHASE 2: the crash took the restore index with it"
scribe-test server stop
started=$(date +%s)
while pgrep -x scribe-server >/dev/null 2>&1; do
    if [ $(( "$(date +%s)" - started )) -ge 15 ]; then
        fail "PHASE 2: the server process outlived the stop"
    fi
    sleep 0.25
done
scribe-test server start
pgrep -x scribe-server >/dev/null 2>&1 || fail "PHASE 2: no replacement server came up"
echo "PHASE 2 PASS: the client was killed and the server cold-restarted"

# ── Phase 3: the relaunched client replays all three tabs ─────────
REPLAYS_BEFORE=$(count_log "replaying a cold-restart snapshot")
FILLED_BEFORE=$(count_log "cold-restart replay filled every restored pane")
TABS_BEFORE=$(count_log "opened a new tab")
launch_client
wait_for_log_growth "replaying a cold-restart snapshot" "$REPLAYS_BEFORE" 25 \
    || fail "PHASE 3: the relaunched client never replayed the snapshot"
wait_for_log_growth "cold-restart replay filled every restored pane" "$FILLED_BEFORE" 30 \
    || fail "PHASE 3: not every restored pane adopted a session"
REPLAY_TABS=$(( $(count_log "opened a new tab") - TABS_BEFORE ))
[ "$REPLAY_TABS" -eq 3 ] || fail "PHASE 3: the replay opened $REPLAY_TABS tabs, expected 3"
echo "PHASE 3 PASS: the replay reopened three tabs and filled every pane"

# ── Phase 4: the region shows the first tab, keyboard included ────
# Let the three new shells reach their prompts before typing at one of them.
sleep 2.0
focus
shot /output/01-restored.png
BEFORE_PX=$(fill_pixels /output/01-restored.png)
type_line "sh $WORK/fill.sh $WORK/after"
wait_for_file "$WORK/after" 15 || fail "PHASE 4: nothing typed after the restore reached a shell"
TYPED_INTO=$(cat "$WORK/after")
[ "$TYPED_INTO" = "$WORK/one" ] \
    || fail "PHASE 4: typing after the restore landed in $TYPED_INTO; the active tab was $WORK/one"
sleep 1.0
shot /output/02-typed-into-restored.png
AFTER_PX=$(fill_pixels /output/02-typed-into-restored.png)
[ "$BEFORE_PX" -lt 100 ] \
    || fail "PHASE 4: the window already held $BEFORE_PX px of $FILL before anything was typed"
[ "$AFTER_PX" -ge "$FILL_PX_MIN" ] \
    || fail "PHASE 4: the first tab took the keyboard but the window shows $AFTER_PX px of $FILL — the region is on another tab"
echo "PHASE 4 PASS: typing landed in the first tab and the region shows it ($AFTER_PX px of $FILL)"

echo ""
echo "PASS: visual cold-restart active-tab test"
echo "  Inspect screenshots in test-output/:"
echo "    00-three-tabs-first-active.png — before the crash, first tab shown"
echo "    01-restored.png                — the window rebuilt after the crash"
echo "    02-typed-into-restored.png     — the first tab, filled by the typed command"
echo "  Snapshot replayed: test-output/snapshot.toml"
