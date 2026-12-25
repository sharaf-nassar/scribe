#!/bin/bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe e2e container (use just e2e-func / e2e-visual)." >&2; exit 99; }
set -e

# --- Phase 1: Send a command to the initial session ---
scribe-test send "$SESSION" 'echo hot-reload-marker\n'
scribe-test wait-output "$SESSION" "hot-reload-marker"
echo "PHASE 1 PASS: initial command executed"

# --- Phase 2: Start a background process that should survive the upgrade ---
scribe-test send "$SESSION" 'sleep 600 &\n'
scribe-test wait-idle "$SESSION" --ms 300

# Remember the session ID.
SAVED_SESSION="$SESSION"

# --- Phase 3: Trigger hot-reload (new server with --upgrade) ---
# The daemon is still connected to the OLD server. We need to:
# 1. Stop the daemon (disconnect from old server)
# 2. Upgrade the server (old -> new via fd handoff)
# 3. Start a new daemon (connects to the new server)
# 4. Reattach to the saved session
scribe-test daemon stop
scribe-test server upgrade
echo "PHASE 3 PASS: server hot-reload completed"

# --- Phase 3b: the successor told its installer that it is serving ---
# Debian postinst decides whether a hot-reload worked from this file rather
# than from the log, so its place, name and `<phase> <pid>` line are a contract
# between the server binary and a root-run shell script that no unit test on
# either side can see across.
RUNTIME_DIR="/run/user/$(id -u)/scribe"
UPGRADE_PHASE="" UPGRADE_STATUS_PID=""
for _ in $(seq 1 100); do
    read -r UPGRADE_PHASE UPGRADE_STATUS_PID < "$RUNTIME_DIR/upgrade-status" 2>/dev/null || true
    [ "$UPGRADE_PHASE" != "ready" ] || break
    sleep 0.1
done
NEW_SERVER_PID="$(cat "$RUNTIME_DIR/scribe-server.pid")"
if [ "$UPGRADE_PHASE" != "ready" ] || [ "$UPGRADE_STATUS_PID" != "$NEW_SERVER_PID" ]; then
    echo "PHASE 3b FAIL: upgrade-status reads '${UPGRADE_PHASE} ${UPGRADE_STATUS_PID}', expected 'ready ${NEW_SERVER_PID}'"
    exit 1
fi
echo "PHASE 3b PASS: successor reported 'ready ${NEW_SERVER_PID}' in upgrade-status"

# --- Phase 4: Reconnect daemon and reattach to the session ---
scribe-test daemon start
scribe-test session attach "$SAVED_SESSION"
echo "PHASE 4 PASS: reattached to session $SAVED_SESSION after upgrade"

# --- Phase 5: Verify the session is alive — send a new command ---
scribe-test send "$SAVED_SESSION" 'echo after-upgrade\n'
scribe-test wait-output "$SAVED_SESSION" "after-upgrade"
echo "PHASE 5 PASS: command executed after hot-reload"

# --- Phase 6: Verify the background process survived ---
scribe-test send "$SAVED_SESSION" 'jobs\n'
scribe-test wait-output "$SAVED_SESSION" "sleep 600"
echo "PHASE 6 PASS: background process survived hot-reload"

# --- Phase 7: Verify screen content was preserved (not blank) ---
# The pre-upgrade output should still be visible in the current snapshot.
scribe-test snapshot "$SAVED_SESSION" /output/post-upgrade.json
# Extract cell characters from JSON (each cell is {"c":"X",...}) into a single
# string and check for the marker. The JSON is cell-by-cell, not a flat string.
CELLS=$(grep -oP '"c": "."' /output/post-upgrade.json | cut -d'"' -f4 | tr -d '\n')
if echo "$CELLS" | grep -qF "hot-reload-marker"; then
    echo "PHASE 7 PASS: screen content preserved after hot-reload"
else
    echo "PHASE 7 FAIL: screen content lost after hot-reload"
    echo "  (first 200 chars of cell content: ${CELLS:0:200})"
    exit 1
fi

# Clean up the background sleep
scribe-test send "$SAVED_SESSION" 'kill %1 2>/dev/null; true\n'
scribe-test wait-idle "$SAVED_SESSION" --ms 300

echo "PASS: hot-reload test completed"
