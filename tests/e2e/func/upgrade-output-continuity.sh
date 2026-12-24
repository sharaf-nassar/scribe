#!/bin/bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe e2e container (use just e2e-func / e2e-visual)." >&2; exit 99; }
# e2e-timeout: 120
set -e

# A hot upgrade must not lose, repeat or tear output that is in flight.
#
# The handoff ships each session as a snapshot of its screen and history plus
# the PTY master fd. Whatever the old server reads off that fd after the
# snapshot was taken is in neither: it has left the kernel, so the new server
# never sees it, and it is not in the state the new server restores. The old
# server therefore has to stop reading before it snapshots, and it has to stop
# on a boundary the restored terminal can continue from — the first half of
# an escape sequence, or a held-back synchronized update (DEC 2026), is parser
# state the snapshot does not carry.
#
# Neither failure shows on an idle shell, which is all the other handoff
# scripts upgrade. This one upgrades under two writers that never go quiet:
#
#   plain  %08d\n, one line every 100 microseconds
#   sync   the same, each line wrapped in its own DEC 2026 begin/end pair, so
#          two bytes in three belong to an escape sequence and the reader is
#          asked to stop inside a synchronized update almost every time
#
# The writers are paced by the clock rather than run flat out so the test is
# the same size on every machine: 10 000 lines a second is fifty times tighter
# than the 5 ms of quiet a reader takes for the end of a burst, and it keeps a
# full second around the handoff inside the default 10 000-row history, which
# is the only record there is to check.
#
# Each writer stops by itself a fixed number of lines after the old server
# process is gone, and records the counter at that moment. The oracle is the
# NEW server's own screen and history for each session: every retained row
# must be exactly one eight-digit number, one more than the row above it,
# from the top of the history to the writer's final line. The first row that
# breaks that is printed.
#
# The run is rejected as inconclusive, not passed, if the retained history
# does not reach back past the handoff — otherwise a gap could simply have
# scrolled out of view.

WORK=/tmp/scribe-upgrade-continuity
RUNTIME_DIR="/run/user/$(id -u)/scribe"
SERVER_LOG=/output/upgrade-output-continuity-server.log
# Narrow panes keep the history snapshot small: it is one JSON object per cell.
COLS=12
ROWS=24
# Microseconds between lines.
LINE_INTERVAL_US=100
# Lines each writer prints after it sees the old server gone (100 ms). With the
# default 10 000-row history this leaves about 9 000 rows — 900 ms — of
# pre-exit output in view; the old server exits within a few milliseconds of
# the handoff, which the readers spend at most 100 ms settling for.
TAIL_LINES=1000
# Least pre-exit history a conclusive run retains.
MIN_LINES_BEFORE_EXIT=4000

fail() {
    echo "FAIL: $*" >&2
    if [ -s "$SERVER_LOG" ]; then
        echo "--- server log around the handoff ---" >&2
        sed 's/\x1b\[[0-9;]*m//g' "$SERVER_LOG" \
            | grep -i -E 'handoff|upgrade|pause|park|settle|timed out|timeout|restor|WARN|ERROR' \
            | tail -60 >&2 || true
    fi
    exit 1
}

rm -rf "$WORK"
mkdir -p "$WORK"

# The writer. Runs inside the session, so its stdout is the PTY under test.
#
#   $1 mode: plain | sync      $2 pid of the server that will be replaced
#   $3 state directory         $4 lines to print after that server is gone
#   $5 microseconds per line
#
# `<mode>.samples` maps the counter to wall-clock time every 128 lines, which
# is how the oracle places the handoff (a timestamp in the server log) on the
# counter. `<mode>.gone` is the counter when the old server was first seen
# gone, `<mode>.last` the count of lines printed in all.
cat >"$WORK/writer.sh" <<'WRITER'
#!/bin/bash
mode=$1 old=$2 dir=$3 tail_lines=$4 interval=$5
case "$mode" in
    sync) fmt='\033[?2026h%08d\n\033[?2026l' ;;
    *) fmt='%08d\n' ;;
esac
i=0
stop=-1
# A writer nobody stops would run forever; this is far past any honest run.
ceiling=5000000
now=${EPOCHREALTIME/[.,]/}
next=$now
while [ "$i" -ne "$stop" ] && [ "$i" -lt "$ceiling" ]; do
    # shellcheck disable=SC2059  # the format is one of the two literals above
    printf "$fmt" "$i"
    i=$((i + 1))
    if [ $((i & 127)) -eq 0 ]; then
        echo "$i $EPOCHREALTIME" >>"$dir/$mode.samples"
        [ -e "$dir/abort" ] && break
    fi
    if [ "$stop" -lt 0 ] && [ ! -d "/proc/$old" ]; then
        echo "$i $EPOCHREALTIME" >"$dir/$mode.gone"
        stop=$((i + tail_lines))
    fi
    # Hold the pace without sleeping: a sleep is a fork per line. A writer the
    # terminal held up resumes at the pace, it does not sprint to catch up.
    next=$((next + interval))
    now=${EPOCHREALTIME/[.,]/}
    if [ "$now" -gt $((next + 5000)) ]; then
        next=$now
    fi
    while [ "$now" -lt "$next" ]; do
        now=${EPOCHREALTIME/[.,]/}
    done
done
echo "$i" >"$dir/$mode.last.tmp"
mv "$dir/$mode.last.tmp" "$dir/$mode.last"
WRITER
chmod +x "$WORK/writer.sh"

# The oracle: read one session's snapshot JSON and check its rows.
cat >"$WORK/check.py" <<'CHECK'
import json
import re
import sys
from datetime import datetime, timezone

snapshot_path, mode, work, server_log, rows_out, min_before = sys.argv[1:7]
min_before = int(min_before)

with open(snapshot_path, encoding="utf-8") as handle:
    snapshot = json.load(handle)
cols = snapshot["cols"]


def rows_of(cells):
    out = []
    for start in range(0, len(cells), cols):
        text = "".join(" " if cell["c"] == "\0" else cell["c"] for cell in cells[start:start + cols])
        out.append(text.rstrip())
    return out


# History is oldest-first and precedes the visible grid.
rows = rows_of(snapshot.get("scrollback", [])) + rows_of(snapshot["cells"])
with open(rows_out, "w", encoding="utf-8") as handle:
    handle.write("\n".join(rows) + "\n")

with open(f"{work}/{mode}.gone", encoding="utf-8") as handle:
    gone = int(handle.read().split()[0])
with open(f"{work}/{mode}.last", encoding="utf-8") as handle:
    printed = int(handle.read().split()[0])
final = printed - 1


def die(message):
    print(f"{mode}: {message}")
    sys.exit(1)


def context(index):
    low, high = max(0, index - 3), min(len(rows), index + 4)
    return "\n".join(
        f"    row {i:>6}{' >' if i == index else '  '} {rows[i]!r}" for i in range(low, high)
    )


number = re.compile(r"^[0-9]{8}$")
# The writer's last line ends its output; below it is the shell's prompt.
ends = [i for i, row in enumerate(rows) if row == f"{final:08d}"]
if not ends:
    tail = "\n".join(f"    {row!r}" for row in rows[-12:])
    die(f"the writer's final line {final:08d} is not on the restored screen; it ends:\n{tail}")
end = ends[-1]
# A history that is not full yet still shows the command that started the
# writer; the numbered rows begin under it.
start = next((i for i in range(end + 1) if number.match(rows[i])), None)
if start is None:
    die("no numbered row survived on the restored screen")

first = int(rows[start])
problems = []
previous = None
for index in range(start, end + 1):
    row = rows[index]
    if not number.match(row):
        what = f"torn or foreign row {row!r} after {previous:08d}"
        # The end of a DEC 2026 marker drawn as text: its first bytes went to
        # the old server's parser, and that state did not cross the handoff.
        for marker in ("[?2026h", "[?2026l"):
            for cut in range(len(marker)):
                if row.startswith(marker[cut:]):
                    what += f" (the last {len(marker) - cut} byte(s) of ESC{marker} drawn as text: an escape sequence was split by the handoff)"
                    break
            else:
                continue
            break
        problems.append((index, what))
        continue
    value = int(row)
    if previous is not None and value != previous + 1:
        if value == previous:
            what = f"line {value:08d} is duplicated"
        elif value > previous:
            missing = value - previous - 1
            what = f"gap: {previous:08d} is followed by {value:08d} ({missing} line(s) missing)"
        else:
            what = f"went backwards: {previous:08d} is followed by {value:08d}"
        problems.append((index, what))
    previous = value

# Place the handoff on the counter. The old server logs the moment it is asked
# to hand over; the writer's samples say which line it had reached by then.
asked_line = None
try:
    stamp = None
    with open(server_log, encoding="utf-8", errors="replace") as handle:
        for line in handle:
            if "received upgrade request from new server" in line:
                match = re.search(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+)Z", line)
                if match:
                    stamp = datetime.strptime(match.group(1), "%Y-%m-%dT%H:%M:%S.%f").replace(
                        tzinfo=timezone.utc
                    ).timestamp()
    if stamp is not None:
        with open(f"{work}/{mode}.samples", encoding="utf-8") as handle:
            for line in handle:
                count, when = line.split()
                if float(when) <= stamp:
                    asked_line = int(count)
except OSError:
    pass

where = (
    f"history holds {first:08d}..{final:08d} ({end - start + 1} rows); "
    f"old server gone at line {gone:08d}"
    + (f", asked to hand over near line {asked_line:08d}" if asked_line is not None else "")
)

if problems:
    index, what = problems[0]
    print(f"{mode}: DISCONTINUITY at row {index}: {what}")
    print(context(index))
    print(f"{mode}: {len(problems)} discontinuity(ies) in all; {where}")
    sys.exit(1)

# Contiguous — but only a history that reaches back past the handoff proves it.
if gone - first < min_before:
    die(
        f"INCONCLUSIVE: only {gone - first} line(s) printed before the old server exited are "
        f"still in the history (need {min_before}); {where}"
    )
if asked_line is not None and first > asked_line:
    die(f"INCONCLUSIVE: the handoff itself has scrolled out of the history; {where}")
if final - gone < 1:
    die(f"INCONCLUSIVE: nothing was printed after the old server exited; {where}")

print(f"{mode}: contiguous across the upgrade; {where}")
CHECK

# --- Phase 1: A server whose log is kept, and two narrow sessions ---
# The entrypoint's server logs nowhere. The handoff's own account of itself is
# the evidence a failure needs, so both servers of the upgrade write to a file.
export SCRIBE_TEST_SERVER_LOG="$SERVER_LOG"
: >"$SERVER_LOG"
scribe-test daemon stop
scribe-test server stop
scribe-test server start
scribe-test daemon start

PLAIN=$(scribe-test session create --cols "$COLS" --rows "$ROWS")
SYNC=$(scribe-test session create --cols "$COLS" --rows "$ROWS")
OLD_PID=$(cat "$RUNTIME_DIR/scribe-server.pid")
[ -d "/proc/$OLD_PID" ] || fail "the server pid file names no live process ($OLD_PID)"
echo "PHASE 1 PASS: two ${COLS}x${ROWS} sessions on server pid $OLD_PID"

# --- Phase 2: Both writers streaming, past a full history ---
scribe-test send "$PLAIN" "$WORK/writer.sh plain $OLD_PID $WORK $TAIL_LINES $LINE_INTERVAL_US\n"
scribe-test send "$SYNC" "$WORK/writer.sh sync $OLD_PID $WORK $TAIL_LINES $LINE_INTERVAL_US\n"
# 20 000 lines each: twice the default history, so every retained row is a
# numbered one and the writers have been at their pace for two seconds.
scribe-test wait-output "$PLAIN" "0002[0-9]{4}" --timeout 30000
scribe-test wait-output "$SYNC" "0002[0-9]{4}" --timeout 30000
echo "PHASE 2 PASS: both writers are streaming"

# --- Phase 3: Hot-reload the server underneath them ---
scribe-test daemon stop
scribe-test server upgrade
echo "PHASE 3 PASS: server hot-reload completed"

# --- Phase 4: The writers must run on and finish by themselves ---
# Each stops TAIL_LINES after the old server is gone. One that never does was
# left with nobody reading its PTY.
for _ in $(seq 1 300); do
    [ -e "$WORK/plain.last" ] && [ -e "$WORK/sync.last" ] && break
    sleep 0.1
done
if [ ! -e "$WORK/plain.last" ] || [ ! -e "$WORK/sync.last" ]; then
    touch "$WORK/abort"
    fail "a writer never finished its $TAIL_LINES lines after the upgrade (plain: $(cat "$WORK/plain.last" 2>/dev/null || echo running), sync: $(cat "$WORK/sync.last" 2>/dev/null || echo running)) — output stopped flowing"
fi
echo "PHASE 4 PASS: both writers kept printing after the upgrade and finished"

# --- Phase 5: Every line, once, in order, in the new server's own state ---
scribe-test daemon start
scribe-test session attach "$PLAIN" >/dev/null
scribe-test session attach "$SYNC" >/dev/null
scribe-test wait-idle "$PLAIN" --ms 500
scribe-test wait-idle "$SYNC" --ms 500
scribe-test snapshot "$PLAIN" "$WORK/plain.json"
scribe-test snapshot "$SYNC" "$WORK/sync.json"

VERDICT=0
for mode in plain sync; do
    python3 "$WORK/check.py" "$WORK/$mode.json" "$mode" "$WORK" "$SERVER_LOG" \
        "/output/upgrade-output-continuity-$mode.rows" "$MIN_LINES_BEFORE_EXIT" || VERDICT=1
done
[ "$VERDICT" -eq 0 ] || fail "output was not contiguous across the upgrade (rows kept in /output/upgrade-output-continuity-*.rows)"
echo "PHASE 5 PASS: both sessions' output is contiguous across the upgrade"

# --- Phase 6: The sessions are still live ---
scribe-test send "$PLAIN" 'echo "AFTER""-UPGRADE"\n'
scribe-test wait-output "$PLAIN" "AFTER-UPGRADE"
echo "PHASE 6 PASS: session still usable after the upgrade"

echo "PASS: upgrade output continuity test completed"
