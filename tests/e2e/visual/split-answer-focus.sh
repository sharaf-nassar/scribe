#!/bin/bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe e2e container (use just e2e-func / e2e-visual)." >&2; exit 99; }
# e2e-timeout: 180
# e2e-env: SCRIBE_SHARE_TAP=1
# e2e-env: SCRIBE_SHARE_TAP_SESSION_CREATED_DELAY_MS=3000
# @lat: [[test#Test Harness#Visual E2E Tests#Tab switching is live#A split answered after its tab was left does not take the keyboard]]
# Scripted E2E: a split whose answer arrives after its tab was left does not
# take the keyboard away from the tab on screen.
#
# A split asks the server for a session and the pane waits for the answer.
# Locally that takes milliseconds; over a remote link it takes long enough to
# switch tabs first. The answer was then attached as the focused session, the
# pane that asked took it, and that pane is in a tab nobody is looking at:
# everything typed went to a shell that is not on screen until the user
# clicked a pane.
#
# The window between the request and its answer is the whole case, so it is
# made wide on purpose: the wire tap holds every `SessionCreated` back for
# three seconds (the server still answers at once, and the frame is recorded
# when it does). That is long enough to press the split chord in tab 1 and the
# next-tab chord after it with ordinary pauses. The record then proves the
# order from the client's side: it asked for the split, it attached tab 2, and
# only after that did it send anything naming the split's session — which it
# cannot do before the held answer has told it the id.
#
# The oracle is the wire. A marker is typed; every byte of it must leave the
# client as `KeyInput` for tab 2's session — the tab the client's last
# reported tree has active — and none of it for the session the split created.
#
# Keys go through XTEST (`xdotool`, no `--window`).
#
# Requires the wire tap with the delayed-answer seam.
set -e

. /tests/visual/lib.bash

CLIENT_LOG="${SCRIBE_CLIENT_LOG:-/output/client.log}"
SERVER_LOG="${SCRIBE_SERVER_LOG:-/output/server.log}"
RECORD="${SHARE_WIRE_RECORD:-/output/share-wire.jsonl}"
ORACLE=/tests/visual/workspace-tree-oracle.py
MARKER="kbdprobe"

fail() {
    echo "FAIL: $1" >&2
    echo "--- wire record summary ---" >&2
    oracle counts >&2 2>/dev/null || true
    echo "--- client log tail ---" >&2
    tail -40 "$CLIENT_LOG" 2>/dev/null >&2 || true
    exit 1
}

# Wait until `oracle count $1` exceeds $2; gives up after $3 seconds.
wait_for_frames() {
    local name="$1" baseline="$2" timeout_secs="$3" started
    started=$(date +%s)
    while [ "$(oracle count "$name")" -le "$baseline" ]; do
        if [ $(( "$(date +%s)" - started )) -ge "$timeout_secs" ]; then
            return 1
        fi
        sleep 0.3
    done
    return 0
}

# Session id of the Nth NEW session the server announced to this client
# (1-based). An attach is answered with `SessionCreated` too, so a tab switch
# repeats an id already seen; only first sightings count.
created_session() {
    python3 - "$RECORD" "$1" <<'PY'
import json, sys

path, wanted = sys.argv[1], int(sys.argv[2])
seen = []
for line in open(path):
    try:
        row = json.loads(line)
    except ValueError:
        continue
    message = row.get("message", {})
    if row.get("dir") == "server" and message.get("type") == "SessionCreated":
        if message["session_id"] not in seen:
            seen.append(message["session_id"])
        if len(seen) == wanted:
            print(seen[-1])
            sys.exit(0)
sys.exit(1)
PY
}

# Row numbers, in the wire record after row $1, of: the first `CreateSession`;
# the first `AttachSessions` naming session $2 after it; the first client
# frame of any kind naming session $3. 0 for one that is missing.
split_order() {
    python3 - "$RECORD" "$1" "$2" "$3" <<'PY'
import json, sys

path, skip, tab2, split = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4]
asked = left = named = 0
with open(path) as record:
    for number, line in enumerate(record, start=1):
        if number <= skip:
            continue
        try:
            row = json.loads(line)
        except ValueError:
            continue
        if row.get("dir") != "client":
            continue
        message = row.get("message", {})
        if not asked and message.get("type") == "CreateSession":
            asked = number
        if asked and not left and message.get("type") == "AttachSessions" \
                and tab2 in message.get("session_ids", []):
            left = number
        if not named and split in line:
            named = number
print(asked, left, named)
PY
}

# ── Phase 0: two tabs, tab 2 on screen ────────────────────────────
# The entrypoint's client asked for its own first shell, so the first session
# announced on this connection is tab 1's and it has already arrived.
wait_for_log_growth "pane adopted a session" 0 30 \
    || fail "PHASE 0: the client's first pane never adopted a session"
focus
TABS=$(count_log "opened a new tab")
send_keys ctrl+shift+t
wait_for_log_growth "opened a new tab" "$TABS" 20 \
    || fail "PHASE 0: ctrl+shift+t never opened a second tab"
TAB1=$(created_session 1) || fail "PHASE 0: no session announced for tab 1 on the wire"
TAB2=$(created_session 2) || fail "PHASE 0: no session announced for tab 2 on the wire"
sleep 1.0
echo "PHASE 0 PASS: tab 1 is $TAB1, tab 2 is $TAB2"

# ── Phase 1: split in tab 1, leave for tab 2 before the answer ────
send_keys ctrl+Prior
# Going back to tab 1 is answered through the same held frame; let it land so
# the only answers still in flight below are the ones this phase causes.
sleep 4.0
ROWS_MARK=$(wc -l <"$RECORD")
SPLITS=$(count_log "split the focused pane")
ADOPTIONS=$(count_log "adopting a freshly created session")
xdotool key --clearmodifiers ctrl+shift+backslash
sleep 0.4
xdotool key --clearmodifiers ctrl+Next
wait_for_log_growth "split the focused pane" "$SPLITS" 15 \
    || fail "PHASE 1: ctrl+shift+backslash never split the pane in tab 1"
SPLIT=""
started=$(date +%s)
until SPLIT=$(created_session 3); do
    if [ $(( "$(date +%s)" - started )) -ge 15 ]; then
        fail "PHASE 1: the server never announced a session for the split"
    fi
    sleep 0.3
done
wait_for_log_growth "adopting a freshly created session" "$ADOPTIONS" 25 \
    || fail "PHASE 1: the held split answer never reached the client"
# Tab 2's attach is answered through the held frame as well; let that land
# too, so nothing is still in flight when the keyboard is tested.
sleep 4.0
read -r ASKED LEFT NAMED <<<"$(split_order "$ROWS_MARK" "$TAB2" "$SPLIT")"
[ "$ASKED" -gt 0 ] && [ "$LEFT" -gt "$ASKED" ] && [ "$NAMED" -gt "$LEFT" ] \
    || fail "PHASE 1: the split was not answered after its tab was left (wire rows: split asked $ASKED, tab 2 attached $LEFT, split session first named $NAMED)"
shot /output/split-answer-01-answered-off-screen.png
echo "PHASE 1 PASS: split $SPLIT was answered after tab 1 was left for tab 2 (wire rows $ASKED < $LEFT < $NAMED)"

# ── Phase 2: the keyboard is still on the tab on screen ───────────
ROWS_BEFORE=$(wc -l <"$RECORD")
xdotool type --delay 40 --clearmodifiers "$MARKER"
sleep 1.5
shot /output/split-answer-02-typed.png
VERDICT=$(python3 - "$RECORD" "$ROWS_BEFORE" "$MARKER" "$TAB1" "$TAB2" "$SPLIT" <<'PY'
import json, sys

path, skip, marker, tab1, tab2, split = sys.argv[1], int(sys.argv[2]), sys.argv[3], *sys.argv[4:7]
names = {tab1: "tab 1", tab2: "tab 2", split: "the split's session"}
typed, active = {}, None
with open(path) as record:
    for number, line in enumerate(record):
        try:
            row = json.loads(line)
        except ValueError:
            continue
        message = row.get("message", {})
        if row.get("dir") != "client":
            continue
        if message.get("type") == "ReportWorkspaceTree":
            leaf = message.get("tree", {}).get("Leaf")
            if leaf:
                active = leaf["session_ids"][leaf["active_tab_index"]]
        if number >= skip and message.get("type") == "KeyInput":
            session = message.get("session_id")
            typed[session] = typed.get(session, "") + bytes(message.get("data", [])).decode("latin-1")
got = "; ".join(f"{names.get(s, s)} got {text!r}" for s, text in typed.items()) or "nothing was typed anywhere"
if active != tab2:
    print(f"BAD the client's last reported tree has {names.get(active, active)} active, not tab 2")
elif typed.get(tab2) != marker or len(typed) != 1:
    print(f"BAD {got}")
else:
    print(f"OK {got}")
PY
)
case "$VERDICT" in
    OK*) ;;
    *) fail "PHASE 2: tab 2 is on screen but the keyboard is not on it: ${VERDICT#BAD }" ;;
esac
echo "PHASE 2 PASS: ${VERDICT#OK } and nothing went to the split off screen"

echo ""
echo "PASS: visual split-answer focus test"
echo "  Wire record: test-output/share-wire.jsonl"
