#!/bin/bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe e2e container (use just e2e-visual-remote-window-clipboard)." >&2; exit 99; }
# e2e-timeout: 240
# e2e-env: SCRIBE_SHARE_TAP=1
# e2e-env: SCRIBE_KEYRING=1
# e2e-env: SCRIBE_SEED_LAN_IFACE=1
# e2e-config: remote-desktop-config.toml
# e2e-docker: --cap-add NET_ADMIN
# Visual + scripted E2E: a copy lands on the clipboard of the machine the person
# working in the session is at.
# @lat: [[test#Test Harness#Visual E2E Tests#Copies in a remote-created window]]
#
# A second real desktop creates a window on this machine, which opens it too
# (see remote-desktop-common.bash for the rig). The two have an X server and so
# a clipboard each. A program in the shared shell then copies over OSC 52, as Pi
# does.
#
# Phases:
#   1. the remote user types: the copy is on their clipboard, the owning
#      machine's keeps what it had, and its client was sent no clipboard frame;
#   2. the owning machine's user clicks in their view and types: the copy is on
#      this clipboard, and the remote one keeps what it had;
#   3. the remote user types again and has the copies back.
set -euo pipefail

# shellcheck source=tests/e2e/visual/relaunch-common.bash
. /tests/visual/relaunch-common.bash
# shellcheck source=tests/e2e/visual/window-manager-common.bash
. /tests/visual/window-manager-common.bash
# shellcheck source=tests/e2e/visual/remote-desktop-common.bash
. /tests/visual/remote-desktop-common.bash

HERE="$DISPLAY"
WINDOW_ID=22222222-3333-4444-8555-666666666666

sleep 1.0
FIRST=$(scribe_windows | head -1)
adopt_window_created_remotely "$WINDOW_ID"
ADOPTED=$(scribe_windows | grep -vx "$FIRST" | head -1)
[ -n "$ADOPTED" ] || fail "setup: the adopted window is not mapped"
shot /output/clip-01-owner.png
remote_shot /output/clip-01-remote.png

seed_clipboard "$HERE" "owner before"
seed_clipboard "$REMOTE_DISPLAY" "remote before"

# ── Phase 1: the remote user copies ───────────────────────────────
focus_remote
copy_on "$REMOTE_DISPLAY" "copied remotely"
wait_until 10 clipboard_is "$REMOTE_DISPLAY" "copied remotely" \
    || fail "PHASE 1: the remote desktop's clipboard holds '$(clipboard_of "$REMOTE_DISPLAY")'; the owning machine's holds '$(clipboard_of "$HERE")'"
sleep 1.0
clipboard_is "$HERE" "owner before" || fail "PHASE 1: the owning machine's clipboard was written"
for frame in ClipboardBridgeWrite ClipboardPromptRequest; do
    [ "$(count_where server "$frame")" -eq 0 ] \
        || fail "PHASE 1: the owning machine's client was sent a $frame"
done
echo "PHASE 1 PASS: the copy went to the remote desktop and nowhere else"

# ── Phase 2: someone at the owning machine takes over the typing ──
eval "$(xdotool getwindowgeometry --shell "$ADOPTED")"
focus_window "$ADOPTED"
xdotool mousemove "$((X + WIDTH / 2))" "$((Y + HEIGHT / 2))" click 1
sleep 1.0
copy_on "$HERE" "copied here"
wait_until 10 clipboard_is "$HERE" "copied here" \
    || fail "PHASE 2: the owning machine's clipboard holds '$(clipboard_of "$HERE")'"
[ "$(count_where server ClipboardBridgeWrite payload="copied here")" -eq 1 ] \
    || fail "PHASE 2: the owning machine's client was not sent the copy exactly once"
clipboard_is "$REMOTE_DISPLAY" "copied remotely" \
    || fail "PHASE 2: a copy made here reached the remote desktop"
echo "PHASE 2 PASS: typing here moved the copies here"

# ── Phase 3: and back ─────────────────────────────────────────────
focus_remote
copy_on "$REMOTE_DISPLAY" "remote again"
wait_until 10 clipboard_is "$REMOTE_DISPLAY" "remote again" \
    || fail "PHASE 3: the remote desktop did not get its copies back"
clipboard_is "$HERE" "copied here" || fail "PHASE 3: the owning machine's clipboard was written"
echo "PHASE 3 PASS: the remote user has the copies back"

echo ""
echo "PASS: copies follow whoever is typing"
echo "  Inspect screenshots in test-output/: clip-01-owner.png, clip-01-remote.png"
