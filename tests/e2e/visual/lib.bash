# Shared helpers for the visual E2E scripts.
#
# Source it first, before the script defines any function of its own:
#
#     . /tests/visual/lib.bash
#
# Each helper is the body most scripts already carried, word for word. A script
# whose rig needs different behaviour keeps its own definition after the source
# line, which replaces the one here. Helpers call each other by name at run
# time, so `focus` and `wait_for_log_growth` use the script's own `find_window`
# and `count_log` when it has them.
#
# What the helpers read from the script:
#   fail                 `focus` calls the script's own `fail <message>`
#   CLIENT_LOG           count_log, last_log_line, launch_client
#   WIN_W WIN_H STATUS_BAR_INSET_PX   window_ink
#   ORACLE RECORD        oracle

# How long `focus` waits after activating the window before returning.
#
# The client's X11 focus guard drops keyboard input for REACTIVATION_DEBOUNCE
# (300 ms, crates/scribe-client/src/x11_focus.rs) after its window goes from
# inactive to active, so a key sent sooner than that is swallowed. This is the
# one place that fact is written down for the helpers below; a script that
# needs another value sets FOCUS_SETTLE_S after sourcing this file.
FOCUS_SETTLE_S=0.8

# Window id of the newest Scribe window, or nothing.
find_window() {
    local wid
    wid=$(xdotool search --class '[Ss]cribe' 2>/dev/null | tail -1)
    [ -z "$wid" ] && wid=$(xdotool search --name '[Ss]cribe' 2>/dev/null | tail -1)
    printf '%s' "$wid"
}

# Activate the window `find_window` names and wait out the focus guard.
focus() {
    local wid
    wid=$(find_window)
    [ -n "$wid" ] || fail "no Scribe window found"
    xdotool windowactivate --sync "$wid" 2>/dev/null \
        || xdotool windowfocus --sync "$wid" 2>/dev/null || true
    sleep "$FOCUS_SETTLE_S"
}

# Send key chords to the focused window and let the client act on them.
send_keys() {
    xdotool key --clearmodifiers "$@"
    sleep 0.5
}

# Screenshot the whole X display into $1.
shot() {
    sleep 0.3
    scrot -o "$1"
    echo "captured $1"
}

# Client-log lines containing the fixed string $1 (0 while there is no log).
count_log() {
    grep -acF "$1" "$CLIENT_LOG" 2>/dev/null || true
}

# Last client-log line containing the fixed string $1, with the tracing
# formatter's ANSI colour codes stripped. They sit between a field name and its
# value (`level\e[0m=\e[0m-1`), so an unstripped line matches no `field=value`
# test.
last_log_line() {
    grep -F "$1" "$CLIENT_LOG" 2>/dev/null | tail -1 | sed -e 's/\x1b\[[0-9;]*m//g'
}

# Wait until the client log holds more than $2 lines matching $1; gives up
# after $3 seconds (default 15).
wait_for_log_growth() {
    local pattern="$1" baseline="$2" timeout_secs="${3:-15}" now started
    started=$(date +%s)
    while true; do
        now=$(count_log "$pattern")
        if [ "$now" -gt "$baseline" ]; then
            return 0
        fi
        if [ $(( "$(date +%s)" - started )) -ge "$timeout_secs" ]; then
            return 1
        fi
        sleep 0.3
    done
}

# Start the client in the background and wait for its first window.
launch_client() {
    scribe-client >>"$CLIENT_LOG" 2>&1 &
    xdotool search --sync --name "Scribe" >/dev/null 2>&1 || true
    sleep 2
}

# Wait up to $1 seconds for every scribe-client process to be gone.
wait_for_client_exit() {
    local timeout_secs="$1" started
    started=$(date +%s)
    while pgrep -f 'scribe-client' >/dev/null 2>&1; do
        if [ $(( "$(date +%s)" - started )) -ge "$timeout_secs" ]; then
            return 1
        fi
        sleep 0.3
    done
    return 0
}

# Changed-pixel count between captures $1 and $2.
pixel_diff() {
    local value
    value=$(compare -metric AE "$1" "$2" null: 2>&1 || true)
    printf '%s' "${value%%.*}"
}

# Lit pixels in the client's grid in capture $1. Rendered text is near-white on
# a near-black background, so a luminance threshold separates ink from pane.
# The status-bar band is dropped first: it is lit whether or not a pane is
# attached, and counting it would let an empty grid clear any floor.
window_ink() {
    local value
    value=$(convert "$1" \
        -gravity North -crop "${WIN_W}x$(( WIN_H - STATUS_BAR_INSET_PX ))+0+0" +repage \
        -colorspace Gray -threshold 35% -format "%[fx:mean*w*h]" info:)
    printf '%s' "${value%.*}"
}

# Query the wire-record oracle: `oracle <subcommand> [args...]`.
oracle() { python3 "$ORACLE" "$RECORD" "$@"; }
