#!/bin/bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe visual e2e container." >&2; exit 99; }
# e2e-config: config-fail-closed-config.invalid
# @lat: [[test#Visual E2E Tests#An unparseable config starts the client fail-closed]]
# A client whose config.toml cannot be parsed does not start on the permissive
# defaults.
#
# The fixture appended to the config is not valid TOML, and what it was trying
# to say is `paste_confirmation = false`. A client that fell back to defaults
# would honour exactly that: the default is off. The client instead starts on
# its fail-closed settings, where a risky paste always asks first, so the same
# gesture paste-confirmation.sh drives with the setting switched on has to park
# the bytes here with the setting unreadable.
set -euo pipefail

# The shared-pane rig is not used: it works by appending a `[remote]` table to
# the config, which is the file this test breaks. The client's own shell is
# enough, because what is asserted is the dialog.
CLIENT_LOG="${SCRIBE_CLIENT_LOG:-/output/client.log}"
RISKY_MARKER=RISKY_PASTE_PROBE
# Where the confirmation dialog is drawn in the 1008x753 window.
DIALOG_REGION=440x200+284+276

fail() {
    echo "FAIL: $1" >&2
    exit 1
}

find_window() {
    local wid
    wid=$(xdotool search --class '[Ss]cribe' 2>/dev/null | head -1)
    [ -n "$wid" ] || wid=$(xdotool search --name '[Ss]cribe' 2>/dev/null | head -1)
    printf '%s' "$wid"
}

focus() {
    WID=$(find_window)
    [ -n "$WID" ] || fail "no Scribe window"
    xdotool windowactivate --sync "$WID" 2>/dev/null \
        || xdotool windowfocus --sync "$WID" 2>/dev/null || true
    sleep 0.4
}

# Capture only the dialog's region, so the status bar's live graphs and the
# shell's own output do not count as change.
shot() {
    focus
    import -window "$WID" +repage -crop "$DIALOG_REGION" +repage "$1" 2>/dev/null \
        || fail "could not capture Scribe window"
}

pixel_diff() {
    local value
    value=$(compare -metric AE "$1" "$2" null: 2>&1 || true)
    printf '%s' "${value%%.*}"
}

STARTED=0
for _ in $(seq 1 80); do
    if grep -q "starting on fail-closed settings" "$CLIENT_LOG" 2>/dev/null; then
        STARTED=1
        break
    fi
    sleep 0.25
done
[ "$STARTED" -eq 1 ] \
    || fail "the client did not report a fail-closed start for an unparseable config"
# Let the window's own shell reach its prompt before typing into it.
sleep 2
echo "PHASE 0 PASS: the client started fail-closed and said so"

# A shell prompt turns bracketed paste on, which the gate treats as safe. `cat`
# does not, so a paste into it is the unprotected case the setting exists for.
focus
xdotool type --clearmodifiers --delay 30 'cat -v'
xdotool key --clearmodifiers Return
sleep 1.5
shot /output/fail-closed-00-baseline.png

printf '%s\033[31m' "$RISKY_MARKER" | xclip -selection clipboard >/dev/null 2>&1
sleep 0.2
focus
xdotool key --clearmodifiers ctrl+shift+v
sleep 0.8
shot /output/fail-closed-01-dialog.png
DIFF=$(pixel_diff /output/fail-closed-00-baseline.png /output/fail-closed-01-dialog.png)
[ "$DIFF" -ge 500 ] || fail "risky paste showed no confirmation dialog ($DIFF pixels changed)"
echo "PHASE 1 PASS: a risky paste asked first although the setting could not be read ($DIFF px)"

# Escape discards the parked bytes: the dialog goes and nothing was typed
# where it stood.
xdotool key --clearmodifiers Escape
sleep 0.8
shot /output/fail-closed-02-dismissed.png
LEFT=$(pixel_diff /output/fail-closed-00-baseline.png /output/fail-closed-02-dismissed.png)
[ "$LEFT" -le 200 ] || fail "the dialog region still differs after Escape ($LEFT pixels)"
echo "PHASE 2 PASS: Escape dismissed the dialog and delivered nothing ($LEFT px)"

xdotool key --clearmodifiers ctrl+c
echo "PASS: an unparseable config starts the client fail-closed"
