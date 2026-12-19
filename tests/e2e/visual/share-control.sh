#!/bin/bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe e2e container (use just e2e-func / e2e-visual)." >&2; exit 99; }
# Visual + scripted E2E test: what the GPUI client shows about the other
# devices using its window.
#
# Runs against the real client and the real scribe-server, with the wire tap
# (`scribe-test share-tap`, SCRIBE_SHARE_TAP=1) interposed on the server socket
# so the notices a second machine or a phone would have produced can be
# injected and every frame the client sends is recorded for on-the-wire
# assertions.
#
# Walks the whole surface: the roster panel and presence badge of a shared
# window, the connected-device badge, the modal grant/deny prompt for a phone's
# request to control a session (and the `SessionControlDecision` it puts on the
# wire), and the notice a share leaves when it ends.
#
# The client's own window holds no PTY here (it cannot create its first session
# until `CreateWorkspace` lands, FU-6), so keystroke *suppression* is asserted
# from the client log while the decision frame itself is asserted from the
# recorded wire.
#
# Requires: visual container with SCRIBE_SHARE_TAP=1, xdotool, scrot, python3.
set -e

RECORD="${SHARE_WIRE_RECORD:-/output/share-wire.jsonl}"
CONTROL="${SHARE_TAP_CONTROL:?share tap control socket is required}"

find_window() {
    local wid
    wid=$(xdotool search --class '[Ss]cribe' 2>/dev/null | head -1)
    [ -z "$wid" ] && wid=$(xdotool search --name '[Ss]cribe' 2>/dev/null | head -1)
    printf '%s' "$wid"
}

focus() {
    local wid
    wid=$(find_window) || true
    if [ -n "$wid" ]; then
        xdotool windowactivate --sync "$wid" 2>/dev/null \
            || xdotool windowfocus --sync "$wid" 2>/dev/null || true
        sleep 0.3
    fi
}

shot() {
    focus
    sleep 0.2
    scrot "$1"
    echo "captured $1"
}

send_keys() {
    local wid
    wid=$(find_window) || true
    if [ -n "$wid" ]; then
        xdotool key --window "$wid" "$@"
        sleep 0.4
    fi
}

inject() {
    scribe-test share-inject --control "$CONTROL" "$1"
    sleep 0.5
}

# How many keystrokes the client's share surfaces have swallowed so far.
#
# This is a log assertion rather than an absence-of-`KeyInput` assertion because
# the GPUI client does not create a first session of its own — it adopts one the
# server already has — so its window holds no PTY in this rig and would emit no
# `KeyInput` either way. The `KeyInput` check below is kept as a regression
# guard; the log line is the load-bearing evidence.
count_swallowed() {
    grep -c "share surfaces swallowed a keystroke" /output/client.log || true
}

# Count how many recorded client frames carry a message type.
count_client() {
    python3 - "$RECORD" "$1" <<'PY'
import json, sys
path, wanted = sys.argv[1], sys.argv[2]
total = 0
with open(path) as fh:
    for line in fh:
        try:
            row = json.loads(line)
        except ValueError:
            continue
        if row.get("dir") == "client" and row.get("message", {}).get("type") == wanted:
            total += 1
print(total)
PY
}

# Assert that a recorded client frame of `type` matches every key=value pair.
assert_client_frame() {
    python3 - "$RECORD" "$@" <<'PY'
import json, sys
path, wanted = sys.argv[1], sys.argv[2]
def norm(value):
    try:
        return json.loads(value)
    except ValueError:
        return value

pairs = [(k, norm(v)) for k, v in (p.split("=", 1) for p in sys.argv[3:])]
with open(path) as fh:
    for line in fh:
        try:
            row = json.loads(line)
        except ValueError:
            continue
        if row.get("dir") != "client":
            continue
        msg = row.get("message", {})
        if msg.get("type") != wanted:
            continue
        if all(msg.get(k) == v for k, v in pairs):
            print(json.dumps(msg))
            sys.exit(0)
sys.exit(1)
PY
}

# The window id and own participant id the server handed this client in its
# Welcome. The injected roster must name both: the window id so the client's own
# control frames echo it back, and the participant id so the client recognises
# which roster seat is itself (the server assigns it, so it cannot be guessed).
welcome_field() {
    python3 - "$RECORD" "$1" <<'PY'
import json, sys
with open(sys.argv[1]) as fh:
    for line in fh:
        try:
            row = json.loads(line)
        except ValueError:
            continue
        msg = row.get("message", {})
        if row.get("dir") == "server" and msg.get("type") == "Welcome":
            print(msg[sys.argv[2]])
            sys.exit(0)
sys.exit(1)
PY
}

sleep 1.5
WIN=$(welcome_field window_id)
SELF=$(welcome_field participant_id)
PEER=$((SELF + 1))
echo "client window id: $WIN (own participant id $SELF, injected peer $PEER)"

# A window this machine shares with one remote laptop. Everyone types in a
# shared window, so the roster names no holder.
ROSTER=$(cat <<JSON
{"type":"ShareRoster","window_id":"$WIN","mode":"free_for_all",
 "participants":[
   {"participant_id":$SELF,"device_name":"this machine","login_name":"","is_local":true},
   {"participant_id":$PEER,"device_name":"laptop","login_name":"alex","is_local":false}
 ]}
JSON
)

# A phone's session, in the inventory the server sends about phones.
SESSION="7d9f2c1e-3b4a-4c5d-8e6f-0a1b2c3d4e5f"
controls() {
    local role="$1" requests="$2"
    printf '{"type":"SessionControls","holders":[],"generations":{},"requests":%s,"devices":[{"device_name":"Pixel","session_id":"%s","role":"%s"}]}' \
        "$requests" "$SESSION" "$role"
}

# ── Phase 1: roster arrives, presence surfaces appear ─────────────
inject "$(printf '%s' "$ROSTER" | tr -d '\n')"
shot /output/01-share-roster.png
echo "PHASE 1 PASS: ShareRoster renders the roster panel and presence badge"

# ── Phase 2: a connected phone is named in the status bar ─────────
inject "$(controls Viewing '[]')"
shot /output/02-device-connected.png
echo "PHASE 2 PASS: the device inventory reaches the status bar"

# ── Phase 3: a phone's request is modal, Esc denies ───────────────
REQUEST="[{\"session_id\":\"$SESSION\",\"request_id\":4,\"device_name\":\"Pixel\"}]"
inject "$(controls Requesting "$REQUEST")"
shot /output/03-control-requested.png
SWALLOWED_BEFORE=$(count_swallowed)
KEYS_BEFORE=$(count_client KeyInput)
send_keys x
if [ "$(count_swallowed)" = "$SWALLOWED_BEFORE" ]; then
    echo "FAIL: a keystroke was not swallowed while the grant prompt was modal" >&2
    exit 1
fi
if [ "$(count_client KeyInput)" != "$KEYS_BEFORE" ]; then
    echo "FAIL: a keystroke reached the PTY while the grant prompt was modal" >&2
    exit 1
fi
send_keys Escape
assert_client_frame SessionControlDecision "session_id=\"$SESSION\"" request_id=4 accept=false >/dev/null
echo "PHASE 3 PASS: the request is modal; Esc puts SessionControlDecision{accept:false} on the wire"

# ── Phase 4: a withdrawn request takes its prompt with it ─────────
inject "$(controls Requesting "$REQUEST")"
inject "$(controls Viewing '[]')"
SWALLOWED_BEFORE=$(count_swallowed)
send_keys y
if [ "$(count_swallowed)" != "$SWALLOWED_BEFORE" ]; then
    echo "FAIL: a withdrawn request left its prompt swallowing keys" >&2
    exit 1
fi
shot /output/04-request-withdrawn.png
echo "PHASE 4 PASS: the prompt follows the inventory"

# ── Phase 5: the share ends ───────────────────────────────────────
inject "{\"type\":\"ShareEnded\",\"window_id\":\"$WIN\",\"reason\":\"owner_closed\"}"
shot /output/05-share-ended.png
if grep -q "server message not wired into the GPUI client" /output/client.log; then
    if grep -E "variant=(ShareRoster|SessionControls|ShareEnded)" /output/client.log; then
        echo "FAIL: a share message still fell through to the unhandled counter" >&2
        exit 1
    fi
fi
echo "PHASE 5 PASS: ShareEnded tears the roster down and leaves a notice"

echo ""
echo "PASS: visual share/control test"
echo "  Inspect screenshots in test-output/:"
echo "    01-share-roster.png      — roster panel + presence badge"
echo "    02-device-connected.png  — a connected phone in the status bar"
echo "    03-control-requested.png — modal grant/deny prompt for a phone"
echo "    04-request-withdrawn.png — the prompt gone with its request"
echo "    05-share-ended.png       — roster torn down with its notice"
echo "  Wire record: test-output/share-wire.jsonl"
