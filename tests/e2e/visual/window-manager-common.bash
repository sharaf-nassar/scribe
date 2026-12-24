# Shared helpers for the window-manager and remote-window-adoption visual E2Es.
# Source after relaunch-common.bash, which supplies RECORD, fail and the waits.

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
