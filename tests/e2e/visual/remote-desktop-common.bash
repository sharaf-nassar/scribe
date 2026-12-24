# Shared helpers for the visual E2Es that put a second desktop beside the owning
# machine's. Source after relaunch-common.bash and window-manager-common.bash.
#
# The other desktop is a real `scribe-client` on an X display of its own, so its
# clipboard, windows and keyboard are its own, with a home of its own. It dials
# the owning machine's real LAN listener over the synthetic LAN the entrypoint
# seeds (SCRIBE_SEED_LAN_IFACE=1): mutual TLS, the approval prompt on the owning
# machine and everything after it are the shipped path. The one thing it borrows
# is its device identity, which it fetches from "its own" local server, and in
# one container that is the same server.
#
# The wire tap sits on the Unix socket, so its record holds the owning machine's
# frames only. What the other desktop was sent is read from its log.

REMOTE_DISPLAY=:98
REMOTE_LOG=/output/remote-desktop.log
REMOTE_HOME=/tmp/remote-desktop-home
LAN_HOST=10.88.0.2
LAN_PORT=46062

on_remote() { DISPLAY="$REMOTE_DISPLAY" "$@"; }

# The owning machine's own clients. Both desktops run the same program under the
# same name; the dial variable is what makes one of them the other machine's.
local_client_pids() {
    local pid environment
    for pid in $(pgrep -x scribe-client); do
        # One that exits in between is nobody's any more.
        environment=$({ tr '\0' '\n' <"/proc/$pid/environ"; } 2>/dev/null) || continue
        grep -q '^SCRIBE_LAN_DIAL=' <<<"$environment" || echo "$pid"
    done
}

remote_windows() { on_remote scribe_windows; }
remote_window_count_is() { [ "$(remote_windows | wc -l)" -eq "$1" ]; }
remote_shot() { on_remote shot "$1"; }

# The owning machine's clipboard, and the other desktop's.
clipboard_of() { DISPLAY="$1" timeout 3 xclip -selection clipboard -o 2>/dev/null || true; }
clipboard_is() { [ "$(clipboard_of "$1")" = "$2" ]; }
seed_clipboard() { printf '%s' "$2" | DISPLAY="$1" xclip -selection clipboard >/dev/null 2>&1; }

# Mark the current network trusted, as the settings window's button does. The
# frame is a msgpack map of one pair behind a big-endian length.
trust_current_network() {
    python3 - "$SCRIBE_RUNTIME_DIR/server.sock" <<'PY'
import socket, struct, sys, time

tag = b"AddCurrentNetworkTrusted"
body = b"\x81\xa4type" + bytes([0xA0 | len(tag)]) + tag
with socket.socket(socket.AF_UNIX) as conn:
    conn.connect(sys.argv[1])
    conn.sendall(struct.pack(">I", len(body)) + body)
    # The server answers nothing on success, and hanging up too soon would lose
    # the request. The caller waits for the listener it brings up.
    time.sleep(2)
PY
}

lan_listener_is_up() { ss -Hltn "sport = :$LAN_PORT" | grep -q .; }

start_remote_display() {
    Xvfb "$REMOTE_DISPLAY" -screen 0 1280x800x24 >/output/remote-xvfb.log 2>&1 &
    sleep 0.5
    on_remote openbox >/dev/null 2>&1 &
    sleep 0.6
    mkdir -p "$REMOTE_HOME/config/scribe" "$REMOTE_HOME/state" "$REMOTE_HOME/data"
    : >"$REMOTE_LOG"
}

# Open window `$1` from the other desktop, creating it when the owning machine
# has no window of that id, and leave its shell focused.
open_remote_window() {
    on_remote env HOME="$REMOTE_HOME" XDG_CONFIG_HOME="$REMOTE_HOME/config" \
        XDG_STATE_HOME="$REMOTE_HOME/state" XDG_DATA_HOME="$REMOTE_HOME/data" \
        SCRIBE_LAN_DIAL="$LAN_HOST:$LAN_PORT" SCRIBE_REMOTE_NAME=owner-machine \
        SCRIBE_REMOTE_WINDOW="$1" scribe-client >>"$REMOTE_LOG" 2>&1 &
}

focus_remote() { on_remote focus_window "$(remote_windows | head -1)"; }

# Type a command and Enter on a display. Text goes in one key at a time through
# XTEST, so it takes the real key path of whichever window has the focus there.
run_on() {
    DISPLAY="$1" xdotool type --clearmodifiers --delay 20 "$2"
    DISPLAY="$1" xdotool key --clearmodifiers Return
}

# Have the program in the focused shell of display `$1` copy `$2` over OSC 52.
copy_on() {
    run_on "$1" "printf '\\033]52;c;%s\\a' $(printf '%s' "$2" | base64 -w0)"
}

# Whether the shell focused on display `$1` runs what is typed at it.
shell_answers_on() {
    local marker="/tmp/answered-$RANDOM$RANDOM"
    run_on "$1" "touch $marker"
    wait_until 10 test -e "$marker"
}

# Bring the other desktop up, have it create window `$1`, approve it on the
# owning machine, and wait for the owning machine to open that window too.
adopt_window_created_remotely() {
    local window="$1" adopted approvals
    trust_current_network
    wait_until 20 lan_listener_is_up || fail "setup: the LAN listener never came up"
    start_remote_display
    adopted=$(count_log "$CLIENT_LOG" "adopted a window another device opened")
    approvals=$(count_where client LanApprovalDecision approve=true)
    open_remote_window "$window"
    wait_for_frame 0 30 server LanApprovalRequest || fail "setup: no approval was asked for"
    sleep 1.5
    focus_window "$(scribe_windows | head -1)"
    send_keys Tab
    send_keys Return
    wait_for_frame "$approvals" 10 client LanApprovalDecision approve=true \
        || fail "setup: the owning machine did not approve the other desktop"
    wait_until 30 remote_window_count_is 1 || fail "setup: the other desktop's window never mapped"
    wait_for_log_growth "$REMOTE_LOG" "opened a new tab" 0 30 \
        || fail "setup: the other desktop got no shell"
    wait_for_log_growth "$CLIENT_LOG" "adopted a window another device opened" "$adopted" 30 \
        || fail "setup: the owning machine never opened the other desktop's window"
    sleep 2.0
}
