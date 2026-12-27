#!/bin/bash
# Offline regression tests for the Debian postinst maintainer script.
#
# Sources only the variable + function definitions from `dist/debian/postinst`
# and exercises individual functions against fixtures (e.g. a real zombie
# child process) without running the full installer or touching the live
# user session.

set -u

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
postinst="${repo_root}/dist/debian/postinst"

# The fixture is not a real privileged package invocation. Ignore host wrapper
# metadata so an inherited SUDO_UID cannot route probes through user services.
unset SUDO_UID PKEXEC_UID

if [ ! -r "$postinst" ]; then
    echo "FAIL: postinst not found at ${postinst}" >&2
    exit 2
fi

# Strip everything from the SERVER_RUNTIME_GENERATION assignment onward — the
# case statement and trailing `exit 0` would otherwise terminate this test
# process when sourced.
eval "$(awk '/^SERVER_RUNTIME_GENERATION="\$\(compute_server_runtime_generation\)"$/{exit} {print}' "$postinst")"
set +e  # postinst sets -e; tests need to inspect non-zero return codes

# `configure` derives these from the invoking user; the fixtures are this one.
PRIVILEGED_USER_UID=""
TARGET_UID="$(id -u)"
# Stand-in clients are `sleep` or `bash` processes, and postinst only signals
# a PID whose executable is the package's client: point it at the stand-in.
client_fixture_is() {
    CLIENT_BIN_PATH="$(readlink "/proc/$1/exe")"
}

failures=0
LAUNCHER_PIDS=()

cleanup() {
    local pid
    for pid in "${LAUNCHER_PIDS[@]:-}"; do
        kill "$pid" 2>/dev/null
    done
    wait 2>/dev/null
}
trap cleanup EXIT

# spawn_zombie prints the PID of a zombie process to stdout. bash auto-reaps
# its own backgrounded children, so we drive the fork from python: the python
# launcher forks a child that exits immediately, then sleeps to keep the
# zombie alive. The launcher PID is recorded in LAUNCHER_PIDS for cleanup.
spawn_zombie() {
    local fifo
    fifo=$(mktemp -u)
    mkfifo "$fifo"
    python3 -u -c '
import os, time
pid = os.fork()
if pid == 0:
    os._exit(0)
print(pid)
time.sleep(60)
' > "$fifo" &
    local py_pid=$!
    LAUNCHER_PIDS+=("$py_pid")
    local zombie_pid
    read -r zombie_pid < "$fifo"
    rm -f "$fifo"

    local tries=0
    while [ "$tries" -lt 100 ]; do
        local state=""
        state=$(awk '/^State:/ {print $2; exit}' "/proc/$zombie_pid/status" 2>/dev/null || true)
        if [ "$state" = "Z" ]; then
            printf '%s\n' "$zombie_pid"
            return 0
        fi
        sleep 0.05
        tries=$((tries + 1))
    done
    echo "spawn_zombie: PID $zombie_pid never entered zombie state" >&2
    return 1
}

# wait_for_exec PID
# A fork that has not exec'd yet still shows this shell's executable, command
# line and environment. Tests that read /proc/PID/exe or /proc/PID/environ
# wait for the program they started to actually be the one running. The
# command line is what is compared, because a `bash -c` stand-in keeps this
# shell's executable.
wait_for_exec() {
    local tries=0
    while cmp -s "/proc/$1/cmdline" "/proc/$$/cmdline" 2>/dev/null && [ "$tries" -lt 200 ]; do
        sleep 0.05
        tries=$((tries + 1))
    done
}

if command -v python3 >/dev/null 2>&1; then
    # ── wait_for_pid_exit treats a zombie as exited ──────────────────────
    zpid=$(spawn_zombie) || exit 1
    if wait_for_pid_exit "$zpid" 5; then
        echo "PASS: wait_for_pid_exit treats zombie PID $zpid as exited"
    else
        echo "FAIL: wait_for_pid_exit blocked on zombie PID $zpid (kill -0 lies on zombies)"
        failures=$((failures + 1))
    fi

    # ── stop_client_processes does not block client relaunch on a zombie ─
    zpid=$(spawn_zombie) || exit 1
    if stop_client_processes "$zpid" >/dev/null 2>&1; then
        echo "PASS: stop_client_processes succeeded with zombie PID $zpid"
    else
        echo "FAIL: stop_client_processes returned non-zero for zombie PID $zpid"
        failures=$((failures + 1))
    fi
else
    echo "SKIP: zombie regressions require python3"
fi

# ── A stopped remote window leaves a record the relaunch can reopen ──────
# The record is read back by the client (`remote_dial::take_reopen_records`),
# so what it must contain lives in one fixture that both sides test against:
# this case requires postinst to write exactly those lines for a process
# launched with them, and remote_dial's tests require the client to reopen a
# window from exactly those lines.
reopen_fixture="$(mktemp -d)"
reopen_record_fixture="$repo_root/tests/install/fixtures/remote-reopen-record"
STATE_DIR="$reopen_fixture"
# shellcheck disable=SC2046  # one KEY=VALUE word per fixture line, on purpose
env $(tr '\n' ' ' < "$reopen_record_fixture") SCRIBE_UNRELATED=1 sleep 60 &
remote_pid=$!
sleep 60 &
local_pid=$!
# `env` execs twice before /proc shows the environment it was asked to set.
while [ "$(readlink "/proc/$remote_pid/exe" 2>/dev/null)" != "$(readlink "/proc/$local_pid/exe" 2>/dev/null)" ] || \
      [ "$(readlink "/proc/$local_pid/exe")" = "$(readlink "/proc/$$/exe")" ]; do
    sleep 0.05
done
client_fixture_is "$local_pid"
stop_client_processes "$remote_pid" "$local_pid" >/dev/null 2>&1
wait "$remote_pid" "$local_pid" 2>/dev/null || true
reopen_record="$(sort "$reopen_fixture/remote-reopen/$remote_pid" 2>/dev/null)"
if [ "$reopen_record" != "$(sort "$reopen_record_fixture")" ]; then
    echo "FAIL: stopped remote window left the record '$(printf '%s' "$reopen_record" | tr '\n' ' ')'"
    failures=$((failures + 1))
elif [ -e "$reopen_fixture/remote-reopen/$local_pid" ]; then
    echo "FAIL: a local client was recorded as a remote window"
    failures=$((failures + 1))
else
    echo "PASS: stop_client_processes records a remote window's dial environment"
fi
rm -rf "$reopen_fixture"
unset STATE_DIR

# ── A client gets ten seconds to flush after SIGTERM, then SIGKILL ───────
# SIGTERM makes every client window write its restore state before exiting.
# This client takes two seconds over it and must be allowed to finish: the
# one-second window postinst used to give SIGKILLed it mid-write.
stop_fixture="$(mktemp -d)"
STATE_DIR="$stop_fixture"
bash -c 'trap "sleep 2; : > \"$1\"; exit 0" TERM; while :; do sleep 0.1; done' \
    _ "$stop_fixture/flushed" &
flushing_pid=$!
wait_for_exec "$flushing_pid"
sleep 0.3  # let it install the trap
client_fixture_is "$flushing_pid"
if ! stop_client_processes "$flushing_pid" >/dev/null 2>&1; then
    echo "FAIL: stop_client_processes gave up on a client that was flushing its state"
    failures=$((failures + 1))
elif [ ! -e "$stop_fixture/flushed" ]; then
    echo "FAIL: stop_client_processes killed a client before it finished flushing its state"
    failures=$((failures + 1))
elif [ "$CLIENT_STOP_WAIT_ATTEMPTS" != "50" ]; then
    echo "FAIL: the client stop window is ${CLIENT_STOP_WAIT_ATTEMPTS} polls of 0.2 s, not the ten seconds the client's own stopper allows"
    failures=$((failures + 1))
else
    echo "PASS: stop_client_processes lets a client finish flushing after SIGTERM"
fi
wait "$flushing_pid" 2>/dev/null || true

# A client that ignores SIGTERM is the one thing postinst kills: unlike the
# client's own stopper it escalates, so an install is never left half done.
bash -c 'trap "" TERM; while :; do sleep 0.1; done' &
stubborn_pid=$!
wait_for_exec "$stubborn_pid"
sleep 0.3
saved_stop_attempts="$CLIENT_STOP_WAIT_ATTEMPTS"
CLIENT_STOP_WAIT_ATTEMPTS=3
if ! stop_client_processes "$stubborn_pid" >/dev/null 2>&1; then
    echo "FAIL: stop_client_processes did not stop a client that ignores SIGTERM"
    failures=$((failures + 1))
elif wait "$stubborn_pid" 2>/dev/null; [ "$?" != "137" ]; then
    echo "FAIL: a client that ignores SIGTERM was not ended by SIGKILL"
    failures=$((failures + 1))
else
    echo "PASS: stop_client_processes escalates to SIGKILL once the window is spent"
fi

# The window is one deadline for every client, not one per client: three that
# ignore SIGTERM cost the window once, where waiting it out per PID held dpkg
# three times as long.
stubborn_pids=()
for _ in 1 2 3; do
    bash -c 'trap "" TERM; while :; do sleep 0.1; done' &
    stubborn_pids+=("$!")
    wait_for_exec "$!"
done
sleep 0.3
CLIENT_STOP_WAIT_ATTEMPTS=10
stop_started="$(date +%s%N)"
stop_client_processes "${stubborn_pids[@]}" >/dev/null 2>&1
stop_status=$?
stop_elapsed_ms=$(( ($(date +%s%N) - stop_started) / 1000000 ))
stubborn_left=0
for stubborn_pid in "${stubborn_pids[@]}"; do
    if wait "$stubborn_pid" 2>/dev/null; [ "$?" != "137" ]; then
        stubborn_left=$((stubborn_left + 1))
    fi
done
# One window is 2 s plus the 1.2 s the function always spends settling; three
# windows would be past 7 s.
if [ "$stop_status" -ne 0 ] || [ "$stubborn_left" -ne 0 ]; then
    echo "FAIL: stop_client_processes did not SIGKILL every client that ignored SIGTERM"
    failures=$((failures + 1))
elif [ "$stop_elapsed_ms" -ge 6000 ]; then
    echo "FAIL: three stubborn clients took ${stop_elapsed_ms} ms: the stop window is being spent once per client"
    failures=$((failures + 1))
else
    echo "PASS: stop_client_processes spends one stop window on all clients together"
fi
CLIENT_STOP_WAIT_ATTEMPTS="$saved_stop_attempts"

# ── Root signals nothing on the say-so of a user-writable file ───────────
# preinst leaves the client PIDs in the user's own runtime directory. A
# process of that user can rewrite the file before postinst reads it, and
# `-1` there used to make root run `kill -9 -1`. Every token is checked
# against /proc first: digits only, above 1, owned by the user, running this
# package's client. `kill` is wrapped here so the test sees every signal the
# script would send, including the ones it must not.
signals_sent="$stop_fixture/signals"
: > "$signals_sent"
sleep 60 &
bystander_pid=$!
wait_for_exec "$bystander_pid"
bash -c 'while :; do sleep 0.1; done' &
genuine_pid=$!
wait_for_exec "$genuine_pid"
client_fixture_is "$genuine_pid"
kill() {
    local arg=""
    printf '%s\n' "$*" >> "$signals_sent"
    # Record everything, forward only what is safe to really send: a
    # regression here must fail this case, not signal every process there is.
    for arg in "$@"; do
        case "$arg" in
            -0|-s|TERM|KILL) continue ;;
        esac
        [[ "$arg" =~ ^[0-9]+$ ]] && [ "$arg" -gt 1 ] || return 1
    done
    builtin kill "$@"
}
CLIENT_STOP_WAIT_ATTEMPTS=5
tamper_output="$(stop_client_processes -1 1 0 -9 '$(id)' '12;34' 99999999999 "$bystander_pid" "$genuine_pid" 2>&1)"
tamper_status=$?
unset -f kill
CLIENT_STOP_WAIT_ATTEMPTS="$saved_stop_attempts"
signalled_tokens="$(grep -v '^-0 ' "$signals_sent" | sed -E 's/^-s [A-Z]+ //' | tr ' ' '\n' | sort -u | tr '\n' ' ')"
if [ "$tamper_status" -ne 0 ] || [ "$signalled_tokens" != "$genuine_pid " ]; then
    echo "FAIL: tampered client list made postinst signal '${signalled_tokens}' instead of only the real client ${genuine_pid}"
    failures=$((failures + 1))
elif ! builtin kill -0 "$bystander_pid" 2>/dev/null; then
    echo "FAIL: postinst signalled a process of the user that is not this package's client"
    failures=$((failures + 1))
elif builtin kill -0 "$genuine_pid" 2>/dev/null && ! pid_is_zombie "$genuine_pid"; then
    echo "FAIL: postinst did not stop the real client among the tampered entries"
    failures=$((failures + 1))
elif [ "$(grep -c 'Not signalling' <<< "$tamper_output")" -ne 7 ]; then
    # 0 names no process at all and is dropped like any PID that has exited.
    echo "FAIL: postinst did not name each of the 7 rejected client-list entries"
    sed 's/^/    | /' <<< "$tamper_output"
    failures=$((failures + 1))
else
    echo "PASS: stop_client_processes signals only this user's running client, whatever the list says"
fi
builtin kill "$bystander_pid" 2>/dev/null
wait "$bystander_pid" "$genuine_pid" 2>/dev/null

# The list itself is read as data: first line only, digits only, no symlink.
printf '%s\n%s\n' "-1 12ab 4242 \$(id) * 77" "9999" > "$stop_fixture/upgrade-client-pids"
read_recorded_client_pids "$stop_fixture/upgrade-client-pids"
recorded_plain="$CLIENT_PIDS"
printf '4242\n' > "$stop_fixture/elsewhere"
ln -s "$stop_fixture/elsewhere" "$stop_fixture/linked-pids"
read_recorded_client_pids "$stop_fixture/linked-pids"
recorded_linked="$CLIENT_PIDS"
read_recorded_client_pids "$stop_fixture/missing"
if [ "$recorded_plain" != "4242 77" ] || [ -n "$recorded_linked" ] || [ -n "$CLIENT_PIDS" ]; then
    echo "FAIL: recorded client list read as '${recorded_plain}' / '${recorded_linked}' / '${CLIENT_PIDS}'"
    failures=$((failures + 1))
else
    echo "PASS: the recorded client list keeps only numbers and is not read through a symlink"
fi
rm -rf "$stop_fixture"
unset STATE_DIR

# ── cold_restart_server: order of the steps, and what decides its result ─
# The same sequence exists in the client (`cold_restart` in
# crates/scribe-client/src/server_lifecycle.rs, pinned there with a fake
# host). systemctl, pkill and pgrep are stubs scoped to this subshell.
(
    cold_fixture="$(mktemp -d)"
    cold_failures=0
    APP_SLUG="scribe"
    SERVICE_NAME="scribe-server"
    SERVER_BIN_PATH="/fixture/scribe-server"
    TARGET_UID="4242"
    XDG_DIR="$cold_fixture"
    mkdir -p "$cold_fixture/scribe"
    SOCK="$cold_fixture/scribe/server.sock"
    polls_seeing_a_server=0
    start_status=0

    run_user_systemctl() {
        echo "systemctl $*" >> "$cold_fixture/calls"
        [ "$1" = "start" ] || return 0
        [ ! -e "$SOCK" ] && [ ! -e "$cold_fixture/scribe/handoff.sock" ] || \
            echo "start-with-stale-socket" >> "$cold_fixture/calls"
        return "$start_status"
    }
    pkill() { echo "pkill $*" >> "$cold_fixture/calls"; }
    pgrep() {
        echo poll >> "$cold_fixture/polls"
        [ "$(wc -l < "$cold_fixture/polls")" -le "$polls_seeing_a_server" ]
    }
    cold_run() {
        : > "$cold_fixture/calls"
        : > "$cold_fixture/polls"
        : > "$SOCK"
        : > "$cold_fixture/scribe/handoff.sock"
        cold_restart_server
    }
    cold_expect() {
        if [ "$(cat "$cold_fixture/calls")" != "$2" ]; then
            echo "FAIL: cold_restart_server $1"
            sed 's/^/    | /' "$cold_fixture/calls"
            cold_failures=$((cold_failures + 1))
        fi
    }

    # A server that exits on SIGTERM is never SIGKILLed.
    polls_seeing_a_server=2
    cold_run || cold_failures=$((cold_failures + 1))
    cold_expect "ran its steps out of order for a server that exits on SIGTERM" \
'systemctl daemon-reload
systemctl stop scribe-server
pkill -u 4242 -f /fixture/scribe-server
systemctl reset-failed scribe-server
systemctl start scribe-server'

    # One that is still there after ten polls is, and the stale sockets are
    # gone before the fresh unit starts either way.
    polls_seeing_a_server=11
    cold_run || cold_failures=$((cold_failures + 1))
    cold_expect "did not escalate to SIGKILL for a server that ignored SIGTERM" \
'systemctl daemon-reload
systemctl stop scribe-server
pkill -u 4242 -f /fixture/scribe-server
pkill -9 -u 4242 -f /fixture/scribe-server
systemctl reset-failed scribe-server
systemctl start scribe-server'

    # Its result is the fresh unit's start, which is what postinst reports.
    polls_seeing_a_server=0
    start_status=1
    if cold_run; then
        echo "FAIL: cold_restart_server reported success for a unit that did not start"
        cold_failures=$((cold_failures + 1))
    fi

    rm -rf "$cold_fixture"
    [ "$cold_failures" -eq 0 ] && echo "PASS: cold_restart_server stops, kills, clears sockets and starts in order"
    exit "$cold_failures"
)
failures=$((failures + $?))

# ── A handoff-ready successor retires a captured predecessor ─────────────
sleep 60 &
retired_pid=$!
LAUNCHER_PIDS+=("$retired_pid")
retired_start="$(awk '{print $22}' "/proc/$retired_pid/stat")"
retired_hash="$(sha256sum "/proc/$retired_pid/exe" | cut -d' ' -f1)"
retired_record="${retired_pid}:${retired_start}:${retired_hash}"
if ! wait_for_server_process_records_exit 1 "$retired_record"; then
    echo "FAIL: captured predecessor PID $retired_pid survived the bounded retirement"
    failures=$((failures + 1))
elif server_process_record_is_alive "$retired_record"; then
    echo "FAIL: bounded retirement returned while predecessor PID $retired_pid was alive"
    failures=$((failures + 1))
else
    wait "$retired_pid" 2>/dev/null || true
    echo "PASS: bounded retirement terminates a captured predecessor"
fi

# A PID and birth time are insufficient authorization to signal after exec.
# The captured executable hash must still match at the moment of retirement.
sleep 60 &
reused_pid=$!
LAUNCHER_PIDS+=("$reused_pid")
reused_start="$(awk '{print $22}' "/proc/$reused_pid/stat")"
reused_record="${reused_pid}:${reused_start}:not-the-running-executable"
if wait_for_server_process_records_exit 1 "$reused_record"; then
    echo "FAIL: bounded retirement accepted a mismatched executable identity"
    failures=$((failures + 1))
elif ! kill -0 "$reused_pid" 2>/dev/null; then
    echo "FAIL: bounded retirement signalled a mismatched executable identity"
    failures=$((failures + 1))
else
    echo "PASS: bounded retirement spares a mismatched executable identity"
fi

# ── Vulkan guard restores the preinst stash without touching a session ───
probe_fixture=$(mktemp -d)
sleep 60 &
session_pid=$!
LAUNCHER_PIDS+=("$session_pid")
STATE_DIR="$probe_fixture/state"
CLIENT_STASH_DIR="$probe_fixture/stash"
CLIENT_BIN_PATH="$probe_fixture/scribe-client"
APP_DISPLAY_NAME="Scribe"
mkdir -p "$STATE_DIR" "$CLIENT_STASH_DIR"
failing_client() {
    printf '#!/bin/sh\n[ "$1" = "--vulkan-probe" ] && exit 1\nexit 0\n' > "$CLIENT_BIN_PATH"
    chmod +x "$CLIENT_BIN_PATH"
}
working_client_at() {
    printf '#!/bin/sh\n[ "$1" = "--vulkan-probe" ] && exit 0\nexit 0\n' > "$1"
    chmod +x "$1"
}

# The copy root installs over /usr/bin comes only from the stash directory
# that belongs to root. One sitting in the user's state directory, where
# older packages kept it and where any process of the user can swap it, is
# never installed; nor is one reached through a symlink.
failing_client
working_client_at "${STATE_DIR}/upgrade-client-binary"
probe_client_vulkan >/dev/null 2>&1
if "$CLIENT_BIN_PATH" --vulkan-probe; then
    echo "FAIL: Vulkan guard installed a client taken from the user's state directory"
    failures=$((failures + 1))
elif [ -e "${STATE_DIR}/upgrade-client-binary" ]; then
    echo "FAIL: Vulkan guard left a legacy stash in the user's state directory"
    failures=$((failures + 1))
else
    working_client_at "$probe_fixture/planted"
    ln -s "$probe_fixture/planted" "$CLIENT_STASH_DIR/client-binary"
    probe_client_vulkan >/dev/null 2>&1
    if "$CLIENT_BIN_PATH" --vulkan-probe; then
        echo "FAIL: Vulkan guard installed a client through a symlinked stash"
        failures=$((failures + 1))
    else
        echo "PASS: Vulkan guard restores only from the root-owned stash"
    fi
    rm -f "$CLIENT_STASH_DIR/client-binary"
fi

# Exercise the real preinst copy, including a short write on a full /run.
eval "$(awk '/^stash_client\(\)/,/^}/' "$repo_root/dist/debian/preinst")"
working_client_at "$CLIENT_BIN_PATH"
working_client_at "$CLIENT_STASH_DIR/client-binary"
mkdir "$probe_fixture/full"
printf '%s\n' '#!/bin/sh' 'printf partial >"$2"; exit 1' >"$probe_fixture/full/cp"
chmod +x "$probe_fixture/full/cp"
PATH="$probe_fixture/full:$PATH" stash_client
if [ -e "$CLIENT_STASH_DIR/client-binary" ]; then
    echo "FAIL: preinst left a partial or stale backup after a failed copy"
    failures=$((failures + 1))
else
    echo "PASS: preinst never publishes a failed copy"
fi
stash_client
failing_client
cp "$CLIENT_BIN_PATH" "$probe_fixture/replacement"
PATH="$probe_fixture/full:$PATH" probe_client_vulkan >/dev/null 2>&1
if ! cmp -s "$CLIENT_BIN_PATH" "$probe_fixture/replacement"; then
    echo "FAIL: a failed restore corrupted the installed binary"
    failures=$((failures + 1))
else
    echo "PASS: a failed restore leaves the installed binary intact"
fi

guard_output="$probe_fixture/guard-output"
if probe_client_vulkan >"$guard_output" 2>&1; then
    echo "FAIL: Vulkan guard accepted a failed probe"
    failures=$((failures + 1))
elif [ "$CLIENT_VULKAN_READY" != "0" ]; then
    echo "FAIL: Vulkan guard left client relaunch enabled"
    failures=$((failures + 1))
elif ! "$CLIENT_BIN_PATH" --vulkan-probe; then
    echo "FAIL: Vulkan guard did not restore the stashed client"
    failures=$((failures + 1))
elif ! kill -0 "$session_pid" 2>/dev/null; then
    echo "FAIL: Vulkan guard disturbed the running session fixture"
    failures=$((failures + 1))
elif ! grep -q 'Vulkan probe failed' "$guard_output" || \
     ! grep -q 'Restored the previous client' "$guard_output"; then
    echo "FAIL: Vulkan guard did not surface the restore warning"
    failures=$((failures + 1))
else
    echo "PASS: Vulkan guard restored the client and left sessions alive"
fi
rm -rf "$probe_fixture"

# Purge only the package's own backup and temporary copy, never a symlink target.
eval "$(awk '/^purge_client_stash\(\)/,/^}/' "$repo_root/dist/debian/postrm")"
stash_fixture=$(mktemp -d)
mkdir "$stash_fixture/real"
touch "$stash_fixture/real/client-binary" "$stash_fixture/real/client-binary.abc123"
ln -s real "$stash_fixture/link"
purge_client_stash "$stash_fixture/link"
if [ ! -f "$stash_fixture/real/client-binary" ]; then
    echo "FAIL: purge followed a symlink to a client stash"
    failures=$((failures + 1))
else
    purge_client_stash "$stash_fixture/real"
    if [ -e "$stash_fixture/real" ]; then
        echo "FAIL: purge left the client backup or temporary copy behind"
        failures=$((failures + 1))
    else
        echo "PASS: purge removes the client stash without following symlinks"
    fi
fi
rm -rf "$stash_fixture"

# ── Upgrade log survives the readiness check and post-upgrade cleanup ────
upgrade_fixture=$(mktemp -d)
PRIVILEGED_USER_UID=""
TARGET_UID="$(id -u)"
STATE_DIR="$upgrade_fixture/state"
HOT_RELOAD_READY_TIMEOUT_SECS=10
mkdir -p "$STATE_DIR"
fake_server="$upgrade_fixture/scribe-server"
cat > "$fake_server" <<'EOF'
#!/bin/sh
echo "IPC server listening"
# Keep writing after handoff like a real successor server, so a log that is
# unlinked after the readiness check grows into an invisible tmpfs inode.
while :; do
    echo "post-handoff output"
    sleep 1
done
EOF
chmod +x "$fake_server"

UPGRADE_PID=""
if ! spawn_upgrade_server "$fake_server"; then
    echo "FAIL: spawn_upgrade_server never observed the bind-ready log line"
    failures=$((failures + 1))
else
    LAUNCHER_PIDS+=("$UPGRADE_PID")
    cleanup_upgrade_state
    # readlink appends " (deleted)" for an unlinked target, so this single
    # comparison catches both a moved log and a log removed underneath the
    # still-running successor.
    server_stdout=$(readlink "/proc/${UPGRADE_PID}/fd/1" 2>/dev/null || true)
    if [ "$server_stdout" != "${STATE_DIR}/upgrade.log" ]; then
        echo "FAIL: upgrade server stdout points at '${server_stdout}', not the state-dir log"
        failures=$((failures + 1))
    elif [ ! -f "${STATE_DIR}/upgrade.log" ]; then
        echo "FAIL: upgrade log was removed while the server still writes to it"
        failures=$((failures + 1))
    else
        echo "PASS: upgrade server keeps a live state-dir log after cleanup"
    fi
fi
kill "$UPGRADE_PID" 2>/dev/null
rm -rf "$upgrade_fixture"

# ── Root never writes through a name the user controls ───────────────────
# The state directory belongs to the user, and postinst runs as root. Each of
# these names used to be truncated, chmod-ed and chown-ed by root: with a
# symlink planted at it, that handed the user the file it pointed to. Every
# write must now leave the symlink's target exactly as it was and end with a
# plain file of its own at the name.
symlink_fixture=$(mktemp -d)
symlink_failures=0
victim="$symlink_fixture/victim"
printf 'not yours\n' > "$victim"
chmod 0644 "$victim"
victim_before="$(stat -c '%a %u %g %s %Y' "$victim")"
STATE_DIR="$symlink_fixture/state"
mkdir -p "$STATE_DIR"

symlink_check() {
    local label="$1" path="$2"
    if [ "$(stat -c '%a %u %g %s %Y' "$victim")" != "$victim_before" ] || \
       [ "$(cat "$victim")" != "not yours" ]; then
        echo "FAIL: ${label}: the symlink's target was written, chmod-ed or chown-ed"
        symlink_failures=$((symlink_failures + 1))
        printf 'not yours\n' > "$victim"
        chmod 0644 "$victim"
        victim_before="$(stat -c '%a %u %g %s %Y' "$victim")"
    elif [ -L "$path" ] || [ ! -f "$path" ]; then
        echo "FAIL: ${label}: no plain file of its own was left at the name"
        symlink_failures=$((symlink_failures + 1))
    fi
}

SERVER_RUNTIME_GENERATION_FILE="$STATE_DIR/server-runtime-generation"
SERVER_RUNTIME_GENERATION="not"
ln -s "$victim" "$SERVER_RUNTIME_GENERATION_FILE"
if ! server_runtime_generation_changed; then
    echo "FAIL: the runtime generation was read through a symlink"
    symlink_failures=$((symlink_failures + 1))
fi
SERVER_RUNTIME_GENERATION="generation-under-test"
record_server_runtime_generation
symlink_check "runtime generation" "$SERVER_RUNTIME_GENERATION_FILE"
if server_runtime_generation_changed || \
   [ "$(stat -c %a "$SERVER_RUNTIME_GENERATION_FILE" 2>/dev/null)" != "600" ]; then
    echo "FAIL: the recorded runtime generation does not read back, or is not private"
    symlink_failures=$((symlink_failures + 1))
fi

ln -s "$victim" "$STATE_DIR/update-restart-required"
write_user_state_file "$STATE_DIR/update-restart-required"
symlink_check "restart-required flag" "$STATE_DIR/update-restart-required"
ln -s "$symlink_fixture/nowhere" "$STATE_DIR/dangling"
write_user_state_file "$STATE_DIR/dangling" "line"
if [ -e "$symlink_fixture/nowhere" ] || [ "$(cat "$STATE_DIR/dangling" 2>/dev/null)" != "line" ]; then
    echo "FAIL: a dangling symlink was followed into a new file"
    symlink_failures=$((symlink_failures + 1))
fi

ln -s "$victim" "$STATE_DIR/upgrade.log"
printf '#!/bin/sh\necho "IPC server listening"\nexec sleep 60\n' > "$symlink_fixture/scribe-server"
chmod +x "$symlink_fixture/scribe-server"
HOT_RELOAD_READY_TIMEOUT_SECS=10
UPGRADE_PID=""
if ! spawn_upgrade_server "$symlink_fixture/scribe-server" >/dev/null 2>&1; then
    echo "FAIL: a symlinked upgrade log kept the successor from being seen ready"
    symlink_failures=$((symlink_failures + 1))
fi
symlink_check "upgrade log" "$STATE_DIR/upgrade.log"
if [ "$(readlink "/proc/${UPGRADE_PID}/fd/1" 2>/dev/null)" != "$STATE_DIR/upgrade.log" ]; then
    echo "FAIL: the successor does not write to the state-dir log that replaced the symlink"
    symlink_failures=$((symlink_failures + 1))
fi
builtin kill "$UPGRADE_PID" 2>/dev/null

# The directory itself: a symlink is refused and its target left alone, a
# missing one is created private, and one owned by somebody else is not safe.
mkdir "$symlink_fixture/victim-dir"
chmod 0755 "$symlink_fixture/victim-dir"
STATE_DIR="$symlink_fixture/linked-state"
ln -s "$symlink_fixture/victim-dir" "$STATE_DIR"
if ensure_state_dir || [ "$(stat -c %a "$symlink_fixture/victim-dir")" != "755" ]; then
    echo "FAIL: a symlinked state directory was accepted or its target was chmod-ed"
    symlink_failures=$((symlink_failures + 1))
fi
STATE_DIR="$symlink_fixture/fresh-state"
if ! ensure_state_dir || [ "$(stat -c %a "$STATE_DIR" 2>/dev/null)" != "700" ]; then
    echo "FAIL: a missing state directory was not created private to the user"
    symlink_failures=$((symlink_failures + 1))
fi
TARGET_UID=$(( $(id -u) + 4242 ))
if state_dir_is_safe; then
    echo "FAIL: a state directory owned by somebody else was accepted"
    symlink_failures=$((symlink_failures + 1))
fi
TARGET_UID="$(id -u)"

if [ "$symlink_failures" -eq 0 ]; then
    echo "PASS: state files and the state directory are written without following a planted symlink"
else
    failures=$((failures + symlink_failures))
fi
rm -rf "$symlink_fixture"
unset STATE_DIR

# ── AI SessionEnd hooks install and clear without payload parsing ────────
if command -v python3 >/dev/null 2>&1; then
    hook_fixture=$(mktemp -d)
    hook_home="$hook_fixture/home"
    hook_capture="$hook_fixture/helper-argv"
    python_capture="$hook_fixture/python-called"
    mkdir -p "$hook_home/.claude" "$hook_home/.codex" "$hook_fixture/bin"

    # Both installers are driven the way postinst, the macOS startup repair
    # and `just setup-{claude,codex}` drive them: the prefix arrives through
    # --hook-source, with no SCRIBE_INSTALL_PREFIX in the environment.
    if ! env -u SCRIBE_INSTALL_PREFIX HOME="$hook_home" \
        bash "$repo_root/dist/setup-claude-hooks.sh" \
            --hook-source "$repo_root/dist" >/dev/null 2>&1; then
        echo "FAIL: Claude SessionEnd hook setup failed"
        failures=$((failures + 1))
    elif ! env -u SCRIBE_INSTALL_PREFIX HOME="$hook_home" \
        bash "$repo_root/dist/setup-codex-hooks.sh" \
            --hook-source "$repo_root/dist" >/dev/null 2>&1; then
        echo "FAIL: Codex SessionEnd hook setup failed"
        failures=$((failures + 1))
    elif ! python3 - "$repo_root" "$hook_home" <<'PY'
import json
import os
import re
import sys

root, home = sys.argv[1:]
dist = os.path.join(root, "dist")

with open(os.path.join(home, ".claude", "settings.json")) as handle:
    claude = json.load(handle)
claude_entry = claude["hooks"]["SessionEnd"]
assert claude_entry == [{
    "hooks": [{
        "type": "command",
        "command": os.path.join(dist, "ai-hook-claude.sh") + " session_end",
    }],
}]

hooks_path = os.path.join(home, ".codex", "hooks.json")
with open(hooks_path) as handle:
    codex = json.load(handle)
codex_entry = codex["hooks"]["SessionEnd"]
assert codex_entry == [{
    "hooks": [{
        "type": "command",
        "command": '"' + os.path.join(dist, "ai-hook-codex.sh") + '" session_end',
        "timeout": 3,
    }],
}]

with open(os.path.join(home, ".codex", "config.toml")) as handle:
    config = handle.read()
trust_key = hooks_path + ":session_end:0:0"
header = "[hooks.state." + json.dumps(trust_key) + "]"
block = config.split(header, 1)[1].split("\n[", 1)[0]
assert re.search(r"^enabled = true$", block, re.MULTILINE)
assert re.search(r'^trusted_hash = "sha256:[0-9a-f]{64}"$', block, re.MULTILINE)
PY
    then
        echo "FAIL: SessionEnd hook registrations or Codex trust state are wrong"
        failures=$((failures + 1))
    else
        echo "PASS: Claude and Codex install unmatched trusted SessionEnd hooks"
    fi

    # ── The Claude installer takes its prefix from --hook-source ─────────
    # `just setup-claude` passes a relative directory, here in the `=`
    # spelling; what gets registered must still be absolute. With neither
    # the flag nor the variable the installer falls back to a packaged
    # location, never to the caller's directory.
    flag_home="$hook_fixture/flag-home"
    default_home="$hook_fixture/default-home"
    mkdir -p "$flag_home/.claude" "$default_home/.claude"
    if ! (cd "$repo_root" && env -u SCRIBE_INSTALL_PREFIX HOME="$flag_home" \
            bash dist/setup-claude-hooks.sh --hook-source=dist >/dev/null 2>&1) || \
       ! (cd "$repo_root" && env -u SCRIBE_INSTALL_PREFIX HOME="$default_home" \
            bash dist/setup-claude-hooks.sh >/dev/null 2>&1); then
        echo "FAIL: Claude hook setup failed with --hook-source=DIR or with no prefix"
        failures=$((failures + 1))
    elif ! python3 - "$repo_root" "$flag_home" "$default_home" <<'PY'
import json
import os
import sys

root, flag_home, default_home = sys.argv[1:]
dist = os.path.join(os.path.realpath(root), "dist")


def registered_dirs(home):
    """Directory of every script the installer registered."""
    with open(os.path.join(home, ".claude", "settings.json")) as handle:
        settings = json.load(handle)
    scripts = [settings["statusLine"]["command"]]
    for entries in settings["hooks"].values():
        for entry in entries:
            scripts.extend(hook["command"].rsplit(" ", 1)[0] for hook in entry["hooks"])
    assert len(scripts) == 8, scripts
    return {os.path.dirname(script) for script in scripts}


assert registered_dirs(flag_home) == {dist}, registered_dirs(flag_home)
(default_dir,) = registered_dirs(default_home)
assert os.path.isabs(default_dir) and default_dir != dist, default_dir
PY
    then
        echo "FAIL: Claude installer did not register the --hook-source prefix"
        failures=$((failures + 1))
    else
        echo "PASS: Claude installer registers the --hook-source prefix and keeps its default"
    fi

    cat > "$hook_fixture/bin/python3" <<'EOF'
#!/bin/sh
: >"$SCRIBE_PYTHON_CAPTURE"
exit 1
EOF
    cat > "$hook_fixture/helper" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >>"$SCRIBE_HOOK_CAPTURE"
cat >/dev/null
EOF
    chmod +x "$hook_fixture/bin/python3" "$hook_fixture/helper"

    printf '{not-json' | PATH="$hook_fixture/bin:/usr/bin:/bin" \
        SCRIBE_HOOK_HELPER="$hook_fixture/helper" \
        SCRIBE_HOOK_CAPTURE="$hook_capture" \
        SCRIBE_PYTHON_CAPTURE="$python_capture" \
        sh "$repo_root/dist/ai-hook-claude.sh" session_end
    printf '{not-json' | PATH="$hook_fixture/bin:/usr/bin:/bin" \
        SCRIBE_HOOK_HELPER="$hook_fixture/helper" \
        SCRIBE_HOOK_CAPTURE="$hook_capture" \
        SCRIBE_PYTHON_CAPTURE="$python_capture" \
        sh "$repo_root/dist/ai-hook-codex.sh" session_end

    if [ -e "$python_capture" ]; then
        echo "FAIL: SessionEnd adapter started a JSON interpreter"
        failures=$((failures + 1))
    elif [ "$(wc -l < "$hook_capture")" -ne 2 ] || \
         ! grep -Fxq -- '--provider=claude_code --event=state_cleared' "$hook_capture" || \
         ! grep -Fxq -- '--provider=codex_code --event=state_cleared' "$hook_capture"; then
        echo "FAIL: SessionEnd adapters did not emit provider state_cleared events"
        failures=$((failures + 1))
    else
        echo "PASS: SessionEnd adapters clear both providers without parsing payloads"
    fi
    rm -rf "$hook_fixture"
else
    echo "SKIP: AI SessionEnd hook regressions require python3"
fi

# ── Agent skill install: fresh, idempotent, regenerating, foreign-safe ───
if command -v python3 >/dev/null 2>&1; then
    skill_fixture=$(mktemp -d)
    skill_home="$skill_fixture/home"
    # A macOS-bundle-shaped prefix makes CLI resolution hermetic: the setup
    # scripts look for Contents/MacOS/scribe next to the Resources prefix
    # before any machine-wide /usr/bin path.
    skill_resources="$skill_fixture/Contents/Resources"
    skill_macos="$skill_fixture/Contents/MacOS"
    mkdir -p "$skill_home/.claude" "$skill_home/.codex" "$skill_resources" "$skill_macos"

    cat > "$skill_macos/scribe" <<'EOF'
#!/bin/sh
if [ "$1" = "agent" ] && [ "$2" = "skill" ]; then
    printf '# Scribe agent control\n\nbody %s\n' "${SCRIBE_FAKE_SKILL_REVISION:-r1}"
    exit 0
fi
echo "unexpected argv: $*" >&2
exit 2
EOF
    chmod +x "$skill_macos/scribe"

    skill_failures=0
    for provider in claude codex; do
        setup_script="$repo_root/dist/setup-${provider}-hooks.sh"
        target="$skill_home/.${provider}/skills/scribe-terminal/SKILL.md"

        if ! HOME="$skill_home" SCRIBE_INSTALL_PREFIX="$skill_resources" \
            bash "$setup_script" >/dev/null 2>&1; then
            echo "FAIL: ${provider} setup with agent skill install failed"
            skill_failures=$((skill_failures + 1))
            continue
        fi
        if [ ! -f "$target" ] || \
           ! grep -q "SCRIBE-MANAGED-SKILL" "$target" || \
           ! grep -q "^name: scribe-terminal$" "$target" || \
           ! grep -q "^body r1$" "$target"; then
            echo "FAIL: ${provider} fresh install did not write the marked generated skill"
            skill_failures=$((skill_failures + 1))
            continue
        fi

        before=$(stat -c '%i %Y' "$target")
        rerun_output=$(HOME="$skill_home" SCRIBE_INSTALL_PREFIX="$skill_resources" \
            bash "$setup_script" 2>&1)
        after=$(stat -c '%i %Y' "$target")
        if [ "$before" != "$after" ] || \
           ! printf '%s' "$rerun_output" | grep -q "skills/scribe-terminal/SKILL.md already up to date"; then
            echo "FAIL: ${provider} rerun with unchanged output rewrote the skill file"
            skill_failures=$((skill_failures + 1))
            continue
        fi

        if ! HOME="$skill_home" SCRIBE_INSTALL_PREFIX="$skill_resources" \
            SCRIBE_FAKE_SKILL_REVISION=r2 bash "$setup_script" >/dev/null 2>&1 || \
           ! grep -q "^body r2$" "$target"; then
            echo "FAIL: ${provider} changed CLI output was not regenerated"
            skill_failures=$((skill_failures + 1))
            continue
        fi

        printf 'my own skill\n' > "$target"
        foreign_output=$(HOME="$skill_home" SCRIBE_INSTALL_PREFIX="$skill_resources" \
            bash "$setup_script" 2>&1)
        foreign_status=$?
        if [ "$foreign_status" -ne 0 ] || \
           [ "$(cat "$target")" != "my own skill" ] || \
           ! printf '%s' "$foreign_output" | grep -q "was not installed by Scribe"; then
            echo "FAIL: ${provider} foreign skill file was not reported and left untouched"
            skill_failures=$((skill_failures + 1))
            continue
        fi

        echo "PASS: ${provider} agent skill installs fresh, idempotently, and refuses foreign files"
    done
    failures=$((failures + skill_failures))
    rm -rf "$skill_fixture"
else
    echo "SKIP: agent skill install regressions require python3"
fi

# ── The two hook installers stay copies of each other where they are ─────
# setup-claude-hooks.sh and setup-codex-hooks.sh carry three blocks that are
# the same code: the --hook-source parsing, the Python prelude with its
# runner, and the agent-skill install. They are deliberately not one sourced
# file — every packaging list that missed the extra asset would turn each
# install into a failure at `source` — so this is what keeps a fix to one
# from being forgotten in the other.
installer_block() {
    awk -v first="$2" -v after="$3" '$0 ~ first {on=1} on && $0 ~ after {exit} on {print}' "$1"
}
installer_drift=0
for installer_range in \
    '--hook-source parsing|^HOOK_SOURCE=""$|^(CLAUDE|CODEX)_DIR=' \
    'Python prelude and runner|^PYTHON_PRELUDE=|^# ── Step 2' \
    'agent-skill install|^# ── Step 3|^__end_of_file__'; do
    IFS='|' read -r installer_label installer_first installer_after <<< "$installer_range"
    claude_block="$(installer_block "$repo_root/dist/setup-claude-hooks.sh" "$installer_first" "$installer_after")"
    codex_block="$(installer_block "$repo_root/dist/setup-codex-hooks.sh" "$installer_first" "$installer_after")"
    if [ "$installer_label" = "agent-skill install" ]; then
        # The step differs in exactly its heading rule, the provider's skill
        # directory and its closing message.
        claude_block="$(sed -e '1d' -e '$d' -e 's#~/\.claude/skills#~/.PROVIDER/skills#' <<< "$claude_block")"
        codex_block="$(sed -e '1d' -e '$d' -e 's#~/\.codex/skills#~/.PROVIDER/skills#' <<< "$codex_block")"
    fi
    if [ "$(wc -l <<< "$claude_block")" -lt 20 ]; then
        echo "FAIL: could not find the ${installer_label} block in setup-claude-hooks.sh"
        installer_drift=$((installer_drift + 1))
    elif [ "$claude_block" != "$codex_block" ]; then
        echo "FAIL: the ${installer_label} differs between setup-claude-hooks.sh and setup-codex-hooks.sh"
        diff <(printf '%s\n' "$claude_block") <(printf '%s\n' "$codex_block") | sed 's/^/    | /'
        installer_drift=$((installer_drift + 1))
    fi
done
if [ "$installer_drift" -eq 0 ]; then
    echo "PASS: the Claude and Codex installers agree on their three shared blocks"
else
    failures=$((failures + installer_drift))
fi

# ── Codex installer: every config.toml spelling, compared and run twice ──
# One PASS/FAIL line per directory under tests/install/fixtures/codex; the
# driver's docstring describes the fixture layout.
if command -v python3 >/dev/null 2>&1; then
    if python3 "$repo_root/tests/install/mixed-hook-groups.py"; then
        echo "PASS: mixed hook groups preserve user handlers and Codex trust on repeat installs"
    else
        echo "FAIL: mixed hook group repair"
        failures=$((failures + 1))
    fi
    codex_fixture_log=$(mktemp)
    python3 "$repo_root/tests/install/codex-config-fixtures.py" "$repo_root" \
        >"$codex_fixture_log" 2>&1
    codex_fixture_status=$?
    cat "$codex_fixture_log"
    codex_fixture_failures=$(grep -c '^FAIL:' "$codex_fixture_log")
    if [ "$codex_fixture_status" -ne 0 ] && [ "$codex_fixture_failures" -eq 0 ]; then
        echo "FAIL: Codex installer fixture driver exited ${codex_fixture_status}"
        codex_fixture_failures=1
    fi
    failures=$((failures + codex_fixture_failures))
    rm -f "$codex_fixture_log"
else
    echo "SKIP: Codex installer fixtures require python3"
fi

# ── setup-pi-extension.sh installs, repairs, and never clobbers unowned files
setup_pi="$repo_root/dist/setup-pi-extension.sh"
pi_extension_fixture=$(mktemp -d)
pi_home="$pi_extension_fixture/home"
mkdir -p "$pi_home/.pi/agent"
pi_settings="$pi_home/.pi/agent/settings.json"
printf '{"theme":"user-owned"}\n' > "$pi_settings"
target="$pi_home/.pi/agent/extensions/scribe-ai-integration.ts"

if ! HOME="$pi_home" bash "$setup_pi" --extension-source "$repo_root/dist" >/dev/null 2>&1; then
    echo "FAIL: setup-pi-extension.sh failed on a fresh install"
    failures=$((failures + 1))
elif ! cmp -s "$target" "$repo_root/dist/pi-extension.ts"; then
    echo "FAIL: setup-pi-extension.sh did not install the packaged extension content"
    failures=$((failures + 1))
elif [ "$(stat -c %a "$target")" != "644" ]; then
    echo "FAIL: setup-pi-extension.sh installed unexpected permissions $(stat -c %a "$target")"
    failures=$((failures + 1))
else
    echo "PASS: setup-pi-extension.sh creates the marked extension on a fresh install"
fi

# Plant an unrelated sibling extension that every later step must preserve.
sibling="$pi_home/.pi/agent/extensions/unrelated-tool.ts"
printf '// some other extension\n' > "$sibling"

before_inode="$(stat -c %i "$target" 2>/dev/null || true)"
rerun_log="$pi_extension_fixture/rerun.log"
if ! HOME="$pi_home" bash "$setup_pi" --extension-source "$repo_root/dist" >"$rerun_log" 2>&1; then
    echo "FAIL: setup-pi-extension.sh failed on an identical rerun"
    failures=$((failures + 1))
elif [ "$(stat -c %i "$target" 2>/dev/null || true)" != "$before_inode" ]; then
    echo "FAIL: setup-pi-extension.sh rewrote the file when content was unchanged"
    failures=$((failures + 1))
else
    echo "PASS: setup-pi-extension.sh is a no-op when content is already current"
fi

printf '// SCRIBE-MANAGED-PI-EXTENSION\n// stale content from an older release\n' > "$target"
before_inode="$(stat -c %i "$target")"
if ! HOME="$pi_home" bash "$setup_pi" --extension-source "$repo_root/dist" >/dev/null 2>&1; then
    echo "FAIL: setup-pi-extension.sh failed to repair stale managed content"
    failures=$((failures + 1))
elif ! cmp -s "$target" "$repo_root/dist/pi-extension.ts"; then
    echo "FAIL: setup-pi-extension.sh left stale managed content in place"
    failures=$((failures + 1))
elif [ "$(stat -c %i "$target")" = "$before_inode" ]; then
    echo "FAIL: setup-pi-extension.sh rewrote stale content in place instead of a temp+rename swap"
    failures=$((failures + 1))
else
    echo "PASS: setup-pi-extension.sh atomically replaces stale managed content"
fi

printf 'not a scribe extension\n' > "$target"
collision_log="$pi_extension_fixture/collision.log"
if HOME="$pi_home" bash "$setup_pi" --extension-source "$repo_root/dist" >/dev/null 2>"$collision_log"; then
    echo "FAIL: setup-pi-extension.sh overwrote an unmarked collision"
    failures=$((failures + 1))
elif ! grep -q "not a scribe extension" "$target"; then
    echo "FAIL: setup-pi-extension.sh modified the unmarked collision target"
    failures=$((failures + 1))
elif [ ! -s "$collision_log" ]; then
    echo "FAIL: setup-pi-extension.sh refused the collision without a readable notice"
    failures=$((failures + 1))
else
    echo "PASS: setup-pi-extension.sh refuses to overwrite an unmarked collision and reports it"
fi

rm -f "$target"
ln -s "$pi_extension_fixture/missing-target" "$target"
if HOME="$pi_home" bash "$setup_pi" --extension-source "$repo_root/dist" >/dev/null 2>&1; then
    echo "FAIL: setup-pi-extension.sh replaced a dangling symlink collision"
    failures=$((failures + 1))
elif [ ! -L "$target" ]; then
    echo "FAIL: setup-pi-extension.sh modified a dangling symlink collision"
    failures=$((failures + 1))
else
    echo "PASS: setup-pi-extension.sh refuses dangling symlink collisions"
fi

rm -f "$target"
mkdir "$target"
if HOME="$pi_home" bash "$setup_pi" --extension-source "$repo_root/dist" >/dev/null 2>&1; then
    echo "FAIL: setup-pi-extension.sh replaced a non-regular collision"
    failures=$((failures + 1))
elif [ ! -d "$target" ]; then
    echo "FAIL: setup-pi-extension.sh modified a non-regular collision"
    failures=$((failures + 1))
else
    echo "PASS: setup-pi-extension.sh refuses non-regular collisions without reading them"
fi

if ! grep -q "some other extension" "$sibling"; then
    echo "FAIL: an unrelated extension file was disturbed by Pi extension setup"
    failures=$((failures + 1))
elif ! grep -q '"theme":"user-owned"' "$pi_settings"; then
    echo "FAIL: Pi settings.json was modified by extension setup"
    failures=$((failures + 1))
else
    echo "PASS: unrelated Pi extensions and settings survive setup"
fi
rm -rf "$pi_extension_fixture"

# ── Beads diagnostic resolves the target user's home, not root HOME ──
beads_fixture=$(mktemp -d)
beads_target_home="$beads_fixture/target-home"
mkdir -p "$beads_target_home/.local/bin"
printf '#!/bin/sh\n: > %q\n' \
    "$beads_fixture/bd-executed" > "$beads_target_home/.local/bin/bd"
chmod +x "$beads_target_home/.local/bin/bd"

getent() {
    [ "$1" = "passwd" ] && [ "$2" = "$TARGET_UID" ] || return 2
    printf 'target:x:%s:%s::%s:/bin/sh\n' \
        "$TARGET_UID" "$TARGET_UID" "$beads_target_home"
}

user_manager_env() {
    [ "$1" = "PATH" ] || return 1
    printf '/usr/bin:/bin\n'
}

TARGET_UID=4242
saved_path="$PATH"
PATH="/usr/bin:/bin"
beads_output="$(diagnose_beads_cli 2>&1)"
beads_status=$?
PATH="$saved_path"

if [ "$beads_status" -ne 0 ]; then
    echo "FAIL: Beads diagnostic failed package configuration"
    failures=$((failures + 1))
elif ! grep -Fq "$beads_target_home/.local/bin/bd" <<< "$beads_output"; then
    echo "FAIL: Beads diagnostic missed the target user's ~/.local/bin/bd"
    failures=$((failures + 1))
elif [ -e "$beads_fixture/bd-executed" ]; then
    echo "FAIL: Beads diagnostic executed bd instead of inspecting it"
    failures=$((failures + 1))
else
    echo "PASS: Beads diagnostic uses the target home with a sanitized PATH"
fi

# Missing bd is advisory because Beads integration is optional.
find_beads_cli() {
    return 1
}
beads_output="$(diagnose_beads_cli 2>&1)"
beads_status=$?
if [ "$beads_status" -ne 0 ]; then
    echo "FAIL: Missing bd made the diagnostic fatal"
    failures=$((failures + 1))
elif ! grep -Fq "The Beads board stays hidden until bd is installed." <<< "$beads_output"; then
    echo "FAIL: Missing bd warning did not explain the hidden board"
    failures=$((failures + 1))
else
    echo "PASS: Missing bd emits a nonfatal Beads board warning"
fi
rm -rf "$beads_fixture"

# ── Legacy prompt-bar colour migration rewrites only what it owns ─────────
# postinst runs this as root over the user's config.toml on every configure,
# so it has to be a no-op on every config it has nothing to say about.
bar_fixture=$(mktemp -d)
bar_config="$bar_fixture/config.toml"
bar_failures=0

bar_expect() {
    local label="$1" expected="$2"
    if [ "$(cat "$bar_config")" != "$expected" ]; then
        echo "FAIL: prompt-bar migration ${label}"
        sed 's/^/    | /' "$bar_config"
        bar_failures=$((bar_failures + 1))
    fi
}

# No legacy key: the file is not even replaced. A same-named key outside
# [appearance] is somebody else's.
printf '[other]\nprompt_bar_bg = "#111111"\n[appearance]\nprompt_bar_second_row_bg = "#222222"\n' > "$bar_config"
bar_before="$(cat "$bar_config")"
bar_inode="$(stat -c %i "$bar_config")"
migrate_prompt_bar_config "$bar_config" >/dev/null
bar_expect "rewrote a config without a legacy key" "$bar_before"
if [ "$(stat -c %i "$bar_config")" != "$bar_inode" ]; then
    echo "FAIL: prompt-bar migration replaced a config it had nothing to change in"
    bar_failures=$((bar_failures + 1))
fi

# The legacy key alone becomes the second-row key; value case, trailing
# comment, every other line and the file mode survive.
printf '# mine\n[appearance]\nprompt_bar_bg = "#1a2b3c"  # keep\nfont = "x"\n\n[terminal]\nscrollback = 5\n' > "$bar_config"
chmod 0640 "$bar_config"
migrate_prompt_bar_config "$bar_config" >/dev/null
bar_expect "mangled a lone legacy key" '# mine
[appearance]
prompt_bar_second_row_bg = "#1A2B3C"  # keep
font = "x"

[terminal]
scrollback = 5'
if [ "$(stat -c %a "$bar_config")" != "640" ]; then
    echo "FAIL: prompt-bar migration changed the config file mode to $(stat -c %a "$bar_config")"
    bar_failures=$((bar_failures + 1))
fi

# With an old first-row override both colours go through the old mixed-fill
# formulas: shell = mix(legacy, first, 14%), first' = mix(shell, first, 50%),
# second' = mix(shell, legacy, 8%).
printf '[appearance]\nprompt_bar_first_row_bg = "#f0e0d0"\nprompt_bar_bg = "#1a2b3c"\n' > "$bar_config"
migrate_prompt_bar_config "$bar_config" >/dev/null
bar_expect "mixed an old two-colour override wrongly" '[appearance]
prompt_bar_first_row_bg = "#949291"
prompt_bar_second_row_bg = "#36424F"'

# A config that already has the new key only loses the dead one.
printf '[appearance]\nprompt_bar_bg = "#1a2b3c"\nprompt_bar_second_row_bg = "#222222"\n' > "$bar_config"
migrate_prompt_bar_config "$bar_config" >/dev/null
bar_expect "did not drop a legacy key beside its replacement" '[appearance]
prompt_bar_second_row_bg = "#222222"'

# A value it cannot parse is left exactly as written.
printf '[appearance]\nprompt_bar_bg = "tomato"\n' > "$bar_config"
bar_before="$(cat "$bar_config")"
migrate_prompt_bar_config "$bar_config" >/dev/null
bar_expect "rewrote a legacy value it could not parse" "$bar_before"

# `configure` reaches the migration through this wrapper, which hands the
# functions to a shell running as the user: the result has to be the same.
printf '[appearance]\nprompt_bar_bg = "#1a2b3c"\n' > "$bar_config"
migrate_prompt_bar_config_as_user "$bar_config" >/dev/null
bar_expect "did not run through the as-user wrapper" '[appearance]
prompt_bar_second_row_bg = "#1A2B3C"'

if [ "$bar_failures" -eq 0 ] && migrate_prompt_bar_config "$bar_fixture/missing.toml"; then
    echo "PASS: prompt-bar migration rewrites only the legacy key and is a no-op otherwise"
else
    failures=$((failures + bar_failures + 1))
fi
rm -rf "$bar_fixture"

# ── Retired workspace-notes cleanup deletes exactly its own files ────────
notes_fixture=$(mktemp -d)
PRIVILEGED_USER_UID=""
WORKSPACE_NOTES_STATE_DIR="$notes_fixture/state/scribe"
mkdir -p "$WORKSPACE_NOTES_STATE_DIR" "$notes_fixture/elsewhere"
: > "$WORKSPACE_NOTES_STATE_DIR/workspace_notes.toml"
: > "$WORKSPACE_NOTES_STATE_DIR/.workspace_notes.toml.abc123.tmp"
: > "$WORKSPACE_NOTES_STATE_DIR/workspace_notes.toml.bak"
: > "$WORKSPACE_NOTES_STATE_DIR/restore.json"
if ! delete_workspace_notes_data; then
    echo "FAIL: workspace-notes cleanup failed on an ordinary state directory"
    failures=$((failures + 1))
elif [ -e "$WORKSPACE_NOTES_STATE_DIR/workspace_notes.toml" ] || \
     [ -e "$WORKSPACE_NOTES_STATE_DIR/.workspace_notes.toml.abc123.tmp" ]; then
    echo "FAIL: workspace-notes cleanup left the notes file or its temp sibling behind"
    failures=$((failures + 1))
elif [ ! -e "$WORKSPACE_NOTES_STATE_DIR/restore.json" ] || \
     [ ! -e "$WORKSPACE_NOTES_STATE_DIR/workspace_notes.toml.bak" ]; then
    echo "FAIL: workspace-notes cleanup deleted a file it does not own"
    failures=$((failures + 1))
elif ! delete_workspace_notes_data; then
    echo "FAIL: workspace-notes cleanup is not idempotent"
    failures=$((failures + 1))
else
    # A state directory that is a symlink could point the deletion anywhere.
    : > "$notes_fixture/elsewhere/workspace_notes.toml"
    WORKSPACE_NOTES_STATE_DIR="$notes_fixture/state/linked"
    ln -s "$notes_fixture/elsewhere" "$WORKSPACE_NOTES_STATE_DIR"
    if delete_workspace_notes_data || [ ! -e "$notes_fixture/elsewhere/workspace_notes.toml" ]; then
        echo "FAIL: workspace-notes cleanup followed a symlinked state directory"
        failures=$((failures + 1))
    else
        echo "PASS: workspace-notes cleanup deletes only its own files and refuses a symlinked directory"
    fi
fi
rm -rf "$notes_fixture"
unset WORKSPACE_NOTES_STATE_DIR

# ── upgrade_running_server: the configure path for a running server ──────
# Each case runs the real function the way dpkg does (`set -e`, called as a
# plain statement) against a fixture state dir, a `sleep` standing in for the
# old server and a script standing in for the newly installed binary.
# systemctl, pgrep, the predecessor retirement, the cold restart and the client
# relaunch are stubs that record their calls, so nothing here can reach the
# live session. The stubs replace postinst functions, so this block stays last.
upgrade_case_dir=""
upgrade_calls=""
old_server_pid=""
cold_restart_status=0

pgrep() {
    kill -0 "$old_server_pid" 2>/dev/null && printf '%s\n' "$old_server_pid"
}
run_user_systemctl() { echo "systemctl $*" >> "$upgrade_calls"; }
# Kept under another name for the cases that need a predecessor really retired.
eval "real_$(declare -f wait_for_server_process_records_exit)"
retire_for_real=""
successor_dies_on_retire=""
wait_for_server_process_records_exit() {
    echo "retire $*" >> "$upgrade_calls"
    if [ -n "$successor_dies_on_retire" ]; then
        kill -KILL "$UPGRADE_PID"
        wait "$UPGRADE_PID" 2>/dev/null || true
    fi
    [ -z "$retire_for_real" ] || real_wait_for_server_process_records_exit "$@"
}
cold_restart_server() {
    echo "cold_restart_server" >> "$upgrade_calls"
    return "$cold_restart_status"
}
stop_client_processes() { echo "stop_client_processes $*" >> "$upgrade_calls"; }
launch_user_binary() { echo "launch_user_binary $*" >> "$upgrade_calls"; }

# upgrade_case_begin NEW_SERVER_SCRIPT_BODY
# The body runs as `scribe-server --upgrade`; "$STATUS" names the status file
# a real successor writes `<phase> <pid>` to.
upgrade_case_begin() {
    upgrade_case_dir="$(mktemp -d)"
    upgrade_calls="$upgrade_case_dir/calls"
    : > "$upgrade_calls"
    cold_restart_status=0

    APP_SLUG="scribe"
    APP_DISPLAY_NAME="Scribe"
    SERVICE_NAME="scribe-server"
    PRIVILEGED_USER_UID=""
    TARGET_UID="$(id -u)"
    XDG_DIR="$upgrade_case_dir"
    STATE_DIR="$upgrade_case_dir/scribe"
    mkdir -p "$STATE_DIR"
    SOCK="$STATE_DIR/server.sock"
    DEFER_COLD_RESTART_FLAG="$STATE_DIR/update-defer-cold-restart"
    RESTART_REQUIRED_FLAG="$STATE_DIR/update-restart-required"
    TAKEOVER_UNCONFIRMED_FLAG="$STATE_DIR/update-takeover-unconfirmed"
    SERVER_RUNTIME_GENERATION_FILE="$STATE_DIR/server-runtime-generation"
    SERVER_RUNTIME_GENERATION="fixture-generation"
    SERVER_BIN_PATH="$upgrade_case_dir/scribe-server"
    CLIENT_BIN_PATH="$upgrade_case_dir/scribe-client"
    CLIENT_VULKAN_READY=1
    SERVER_PROCESS_SCAN_OK=1
    ORIGINAL_SERVER_RECORDS=("fixture-record")
    WORKSPACE_NOTES_CLEANUP_SAFE=0
    WORKSPACE_NOTES_CLEANUP_BLOCK_REASON=""
    HOT_RELOAD_READY_TIMEOUT_SECS=3
    HOT_RELOAD_RESTORE_TIMEOUT_SECS=2
    HOT_RELOAD_PREDECESSOR_GRACE_SECS=15
    retire_for_real=""

    printf '#!/bin/sh\nSTATUS=%q\n%s\n' "$STATE_DIR/upgrade-status" "$1" > "$SERVER_BIN_PATH"
    chmod +x "$SERVER_BIN_PATH"
    # A client recorded by preinst whose binary differs from the installed one.
    printf 'client\n' > "$CLIENT_BIN_PATH"
    printf '%s ' "$$" > "$STATE_DIR/upgrade-client-pids"

    sleep 60 &
    old_server_pid=$!
    # The cases compare /proc/PID/exe against the installed binary.
    wait_for_exec "$old_server_pid"
}

# Runs the function and loads the outcome variables it left behind. A function
# that `set -e` cut short leaves no result file, which every case treats as a
# failure through the empty SERVER_READY.
upgrade_case_run() {
    SERVER_READY="" SERVER_COLD_RESTARTED="" SERVER_RESTART_DEFERRED="" UPGRADE_PID=""
    SERVER_STILL_RESTORING=""
    WORKSPACE_NOTES_CLEANUP_SAFE=0
    (
        set -e
        upgrade_running_server
        {
            printf 'SERVER_READY=%q\n' "$SERVER_READY"
            printf 'SERVER_COLD_RESTARTED=%q\n' "$SERVER_COLD_RESTARTED"
            printf 'SERVER_RESTART_DEFERRED=%q\n' "$SERVER_RESTART_DEFERRED"
            printf 'SERVER_STILL_RESTORING=%q\n' "$SERVER_STILL_RESTORING"
            printf 'UPGRADE_PID=%q\n' "${UPGRADE_PID:-}"
            printf 'WORKSPACE_NOTES_CLEANUP_SAFE=%q\n' "$WORKSPACE_NOTES_CLEANUP_SAFE"
        } > "$upgrade_case_dir/result"
    ) > "$upgrade_case_dir/output" 2>&1 < /dev/null
    # shellcheck disable=SC1091
    [ ! -r "$upgrade_case_dir/result" ] || . "$upgrade_case_dir/result"
}

upgrade_case_called() { grep -q "^$1" "$upgrade_calls"; }
upgrade_case_said() { grep -qF -- "$1" "$upgrade_case_dir/output"; }

upgrade_case_stop_old_server() {
    if kill "$old_server_pid" 2>/dev/null; then
        wait "$old_server_pid" 2>/dev/null
    fi
}

upgrade_case_end() {
    [ -z "$UPGRADE_PID" ] || kill "$UPGRADE_PID" 2>/dev/null
    upgrade_case_stop_old_server
    rm -rf "$upgrade_case_dir"
}

upgrade_case_fail() {
    echo "FAIL: $1"
    sed 's/^/    | /' "$upgrade_case_dir/output" "$upgrade_calls" 2>/dev/null
    failures=$((failures + 1))
}

# An install that changed neither the binary nor the runtime contract leaves
# the server alone, and still relaunches a client whose binary did change.
upgrade_case_begin 'exit 1'
cp "/proc/$old_server_pid/exe" "$SERVER_BIN_PATH"
printf '%s\n' "$SERVER_RUNTIME_GENERATION" > "$SERVER_RUNTIME_GENERATION_FILE"
: > "$DEFER_COLD_RESTART_FLAG"
upgrade_case_run
if [ "$SERVER_READY" != "1" ] || [ -n "$UPGRADE_PID" ] || [ -e "$STATE_DIR/upgrade.log" ]; then
    upgrade_case_fail "an unchanged server binary and runtime still started a hot-reload"
elif upgrade_case_called "systemctl" || upgrade_case_called "retire" || \
     upgrade_case_called "cold_restart_server"; then
    upgrade_case_fail "an unchanged server was stopped, retired or cold-restarted"
elif [ -e "$RESTART_REQUIRED_FLAG" ] || [ -e "$TAKEOVER_UNCONFIRMED_FLAG" ]; then
    upgrade_case_fail "an unchanged server was reported to the updater as a failed update"
elif ! upgrade_case_called "stop_client_processes $$" || \
     ! upgrade_case_called "launch_user_binary $CLIENT_BIN_PATH"; then
    upgrade_case_fail "a changed client was not relaunched beside an unchanged server"
else
    echo "PASS: unchanged server is left running and a changed client is relaunched"
fi
upgrade_case_end

# A successor that reports readiness retires the captured predecessor, records
# the runtime generation and is never signalled or cold-restarted over. This
# one is a binary that predates the status file: its readiness log line is the
# only signal it gives, and the installer still has to accept it.
upgrade_case_begin 'echo "IPC server listening"; exec sleep 60'
upgrade_case_run
if [ "$SERVER_READY" != "1" ] || ! upgrade_case_said "hot-reloaded successfully"; then
    upgrade_case_fail "a ready successor was not reported as a successful hot-reload"
elif ! kill -0 "$UPGRADE_PID" 2>/dev/null || upgrade_case_called "cold_restart_server"; then
    upgrade_case_fail "a ready successor was stopped or cold-restarted over"
elif ! upgrade_case_called "systemctl stop --no-block scribe-server" || \
     ! upgrade_case_called "retire 50 fixture-record"; then
    upgrade_case_fail "a ready successor did not retire the captured predecessor"
elif [ "$(cat "$SERVER_RUNTIME_GENERATION_FILE" 2>/dev/null)" != "fixture-generation" ]; then
    upgrade_case_fail "a successful hot-reload did not record the runtime generation"
elif [ "$WORKSPACE_NOTES_CLEANUP_SAFE" != "1" ] || [ -e "$STATE_DIR/upgrade-client-pids" ]; then
    upgrade_case_fail "a retired predecessor did not open the cleanup gate or preinst state was left behind"
elif ! upgrade_case_called "launch_user_binary $CLIENT_BIN_PATH"; then
    upgrade_case_fail "a changed client was not relaunched after a successful hot-reload"
else
    echo "PASS: ready successor without a status file is accepted on its log line"
fi
upgrade_case_end

# A successor that has not taken the sessions over within the window is the
# one case that may be stopped: the old server still serves every session.
# Under the in-app updater's defer flag nothing else is restarted either: the
# old server and its clients are left alone and the restart waits for consent.
upgrade_case_begin 'exec sleep 60'
: > "$DEFER_COLD_RESTART_FLAG"
upgrade_case_run
if [ "$SERVER_RESTART_DEFERRED" != "1" ] || [ ! -e "$RESTART_REQUIRED_FLAG" ] || \
   [ -e "$DEFER_COLD_RESTART_FLAG" ]; then
    upgrade_case_fail "a failed handoff under the defer flag did not defer the cold restart"
elif ! kill -0 "$old_server_pid" 2>/dev/null || upgrade_case_called "cold_restart_server" || \
     upgrade_case_called "systemctl" || upgrade_case_called "retire"; then
    upgrade_case_fail "a deferred cold restart still touched the old server"
elif kill -0 "$UPGRADE_PID" 2>/dev/null; then
    upgrade_case_fail "a successor that never took over was left running"
elif upgrade_case_called "stop_client_processes" || upgrade_case_called "launch_user_binary" || \
     ! upgrade_case_said "Skipping client relaunch until the deferred cold restart is approved."; then
    upgrade_case_fail "a deferred cold restart relaunched the client"
elif [ -e "$SERVER_RUNTIME_GENERATION_FILE" ] || [ "$WORKSPACE_NOTES_CLEANUP_SAFE" = "1" ]; then
    upgrade_case_fail "a deferred cold restart recorded the new runtime generation or opened the cleanup gate"
else
    echo "PASS: successor that never took over is stopped and the cold restart is deferred"
fi
upgrade_case_end

# With the old server gone there is nothing left to protect, so the same
# failure cold-restarts without asking and relaunches the client it took down.
upgrade_case_begin 'exit 1'
upgrade_case_stop_old_server
upgrade_case_run
if [ "$SERVER_COLD_RESTARTED" != "1" ] || [ "$SERVER_READY" != "1" ] || \
   ! upgrade_case_called "cold_restart_server"; then
    upgrade_case_fail "a failed handoff with no old server did not cold-restart"
elif [ "$(cat "$SERVER_RUNTIME_GENERATION_FILE" 2>/dev/null)" != "fixture-generation" ]; then
    upgrade_case_fail "a cold restart did not record the runtime generation"
elif ! upgrade_case_called "launch_user_binary $CLIENT_BIN_PATH"; then
    upgrade_case_fail "a cold restart did not relaunch the client"
else
    echo "PASS: failed handoff with no old server cold-restarts and relaunches the client"
fi
upgrade_case_end

# The typed status file alone carries a hot-reload: this successor logs
# nothing, as a real one does under RUST_LOG=warn, and must still be seen
# taking over and then serving.
upgrade_case_begin 'printf "committed %s\n" "$$" > "$STATUS"; sleep 1
printf "ready %s\n" "$$" > "$STATUS"; exec sleep 60'
upgrade_case_run
if [ "$SERVER_READY" != "1" ] || [ "$SERVER_STILL_RESTORING" != "0" ] || \
   ! upgrade_case_said "hot-reloaded successfully"; then
    upgrade_case_fail "a successor that reported ready only through the status file was not accepted"
elif ! kill -0 "$UPGRADE_PID" 2>/dev/null || upgrade_case_called "cold_restart_server"; then
    upgrade_case_fail "a successor that reported ready through the status file was stopped"
elif ! upgrade_case_called "retire 50 fixture-record" || \
     ! upgrade_case_called "launch_user_binary $CLIENT_BIN_PATH"; then
    upgrade_case_fail "a status-file hot-reload skipped predecessor retirement or the client relaunch"
else
    echo "PASS: successor is accepted on the status file with nothing in its log"
fi
upgrade_case_end

# A successor that took the sessions over and is still restoring them when
# every wait has run out owns all the PTYs. It must not be signalled, must not
# be cold-restarted over, and no client is stopped for a relaunch; the old
# server it replaced is still retired, since that is what may be blocking it.
upgrade_case_begin 'printf "committed %s\n" "$$" > "$STATUS"; exec sleep 60'
upgrade_case_run
if ! kill -0 "$UPGRADE_PID" 2>/dev/null; then
    upgrade_case_fail "a committed successor that was slow to restore was killed"
elif upgrade_case_called "cold_restart_server"; then
    upgrade_case_fail "a committed successor that was slow to restore was cold-restarted over"
elif [ "$SERVER_STILL_RESTORING" != "1" ] || [ "$SERVER_READY" != "0" ] || \
     [ "$SERVER_COLD_RESTARTED" != "0" ] || [ "$SERVER_RESTART_DEFERRED" != "0" ]; then
    upgrade_case_fail "a committed successor that was slow to restore was not reported as still restoring"
elif upgrade_case_said "hot-reloaded successfully" || \
     ! upgrade_case_said "It was left running (PID ${UPGRADE_PID})"; then
    upgrade_case_fail "a still-restoring successor was reported as a finished hot-reload"
elif upgrade_case_called "stop_client_processes" || upgrade_case_called "launch_user_binary" || \
     ! upgrade_case_said "Skipping client relaunch until the server finishes restoring sessions."; then
    upgrade_case_fail "a client was relaunched against a server that is still restoring"
elif ! upgrade_case_called "systemctl stop --no-block scribe-server" || \
     ! upgrade_case_called "retire 50 fixture-record"; then
    upgrade_case_fail "a committed handoff did not retire the predecessor it replaced"
elif [ "$(cat "$SERVER_RUNTIME_GENERATION_FILE" 2>/dev/null)" != "fixture-generation" ]; then
    upgrade_case_fail "a committed handoff did not record the runtime generation"
elif [ -e "$RESTART_REQUIRED_FLAG" ]; then
    upgrade_case_fail "a committed handoff asked for a cold restart"
else
    echo "PASS: committed successor that is still restoring is left running and reported"
fi
upgrade_case_end

# The same outcome for a binary that predates the status file: its
# "handoff received" line is logged after the ACK, so it too marks a successor
# that must not be stopped.
upgrade_case_begin 'echo "handoff received — reconstructing sessions"; exec sleep 60'
upgrade_case_run
if ! kill -0 "$UPGRADE_PID" 2>/dev/null || upgrade_case_called "cold_restart_server"; then
    upgrade_case_fail "a successor whose log shows a received handoff was stopped or cold-restarted over"
elif [ "$SERVER_STILL_RESTORING" != "1" ]; then
    upgrade_case_fail "a successor whose log shows a received handoff was not reported as still restoring"
else
    echo "PASS: successor without a status file is left running once its log shows the handoff"
fi
upgrade_case_end

# A status file that names another process is a leftover, not this successor's
# word: it must neither count as ready nor shield a successor from being
# stopped when it never took over.
upgrade_case_begin 'printf "ready 1\n" > "$STATUS"; exec sleep 60'
: > "$DEFER_COLD_RESTART_FLAG"
upgrade_case_run
if [ "$SERVER_RESTART_DEFERRED" != "1" ] || upgrade_case_said "hot-reloaded successfully" || \
   upgrade_case_called "retire"; then
    upgrade_case_fail "a status file naming another process was taken as this successor's readiness"
elif kill -0 "$UPGRADE_PID" 2>/dev/null; then
    upgrade_case_fail "a status file naming another process kept an uncommitted successor running"
else
    echo "PASS: status file naming another process is ignored"
fi
upgrade_case_end

# A ready report is evidence about a specific process at a past instant.
for report in 'printf "ready %s\n" "$$" > "$STATUS"' 'echo "IPC server listening"'; do
    upgrade_case_begin "$report; exit 0"
    upgrade_case_stop_old_server
    upgrade_case_run
    if [ "$SERVER_COLD_RESTARTED" != "1" ] || upgrade_case_said "hot-reloaded successfully" || \
       upgrade_case_called "systemctl stop"; then
        upgrade_case_fail "a dead successor was accepted on $report"
    else
        echo "PASS: dead successor rejected on $report"
    fi
    upgrade_case_end
done

upgrade_case_begin 'exit 0'
UPGRADE_PID="$old_server_pid"
UPGRADE_START_TIME="wrong-birth"
UPGRADE_LOG="$STATE_DIR/upgrade.log"
echo 'IPC server listening' > "$UPGRADE_LOG"
if wait_for_upgrade_ready 0 || upgrade_handoff_committed; then
    upgrade_case_fail "a reused PID was accepted as the successor"
else
    echo "PASS: successor PID reuse invalidates the ready report"
fi
if command -v python3 >/dev/null 2>&1; then
    spawn_zombie > "$upgrade_case_dir/zombie" || exit 1
    read -r UPGRADE_PID < "$upgrade_case_dir/zombie"
    UPGRADE_START_TIME="$(awk '{print $22}' "/proc/$UPGRADE_PID/stat")"
    printf 'ready %s\n' "$UPGRADE_PID" > "$STATE_DIR/upgrade-status"
    if wait_for_upgrade_ready 0 || upgrade_handoff_committed; then
        upgrade_case_fail "a zombie successor was accepted as ready"
    else
        echo "PASS: zombie successor rejected despite its ready marker and log"
    fi
fi
UPGRADE_PID=""
upgrade_case_end

upgrade_case_begin 'printf "ready %s\n" "$$" > "$STATUS"; exec sleep 60'
upgrade_case_stop_old_server
successor_dies_on_retire=1
upgrade_case_run
successor_dies_on_retire=""
if [ "$SERVER_COLD_RESTARTED" != "1" ] || upgrade_case_said "hot-reloaded successfully"; then
    upgrade_case_fail "a successor that died during predecessor retirement was reported as ready"
else
    echo "PASS: successor that dies during predecessor retirement is replaced by a cold restart"
fi
upgrade_case_end

# With no PID there is no successor to leave running: bring a server back.
upgrade_case_begin 'exit 0'
upgrade_case_stop_old_server
eval "real_$(declare -f run_user_command)"
run_user_command() { return 1; }
PRIVILEGED_USER_UID=fixture
upgrade_case_run
eval "$(declare -f real_run_user_command | sed '1s/^real_//')"
PRIVILEGED_USER_UID=""
if [ "$SERVER_COLD_RESTARTED" != "1" ] || [ "$SERVER_STILL_RESTORING" != "0" ]; then
    upgrade_case_fail "a successor that could not be launched was reported as still restoring"
else
    echo "PASS: failed successor launch falls back to a cold restart"
fi
upgrade_case_end

for report in 'printf "ready %s partial 2/3\n" "$$" > "$STATUS"' \
              'echo "IPC server listening; partial restore 2/3"'; do
    upgrade_case_begin "$report; exec sleep 60"
    upgrade_case_run
    if [ "$SERVER_READY" != "1" ] || ! upgrade_case_said "restored only 2/3" || \
       upgrade_case_said "hot-reloaded successfully" || upgrade_case_said "All terminal sessions" || \
       ! kill -0 "$UPGRADE_PID" 2>/dev/null || upgrade_case_called "cold_restart_server" || \
       ! upgrade_case_called "retire" || ! upgrade_case_called "launch_user_binary"; then
        upgrade_case_fail "a partial restore did not report and serve the survivors on $report"
    else
        echo "PASS: partial restore reports counts and serves surviving sessions on $report"
    fi
    upgrade_case_end
done

# A successor that took over and then died has lost the sessions already, and
# the old server exited on its ACK: there is nothing left to protect, so the
# cold restart that brings a server back runs without a prompt.
upgrade_case_begin 'printf "committed %s\n" "$$" > "$STATUS"; exit 1'
upgrade_case_stop_old_server
upgrade_case_run
if [ "$SERVER_COLD_RESTARTED" != "1" ] || ! upgrade_case_called "cold_restart_server" || \
   [ "$SERVER_STILL_RESTORING" != "0" ]; then
    upgrade_case_fail "a successor that died after taking over was not replaced by a cold restart"
else
    echo "PASS: successor that died after taking over is replaced by a cold restart"
fi
upgrade_case_end

# The last look before the one signal this script sends a successor: a
# handoff that committed after the wait gave up must turn the stop into a
# refusal, and only a successor with nothing to its name is stopped.
upgrade_case_begin 'exit 0'
UPGRADE_LOG="$STATE_DIR/upgrade.log"
: > "$UPGRADE_LOG"
UPGRADE_PID="$(sh -c 'sleep 60 >/dev/null 2>&1 & echo $!')"
read_upgrade_birth || exit 1
UPGRADE_START_TIME="$UPGRADE_BIRTH"
printf 'committed %s\n' "$UPGRADE_PID" > "$STATE_DIR/upgrade-status"
if stop_uncommitted_upgrade_server; then
    upgrade_case_fail "a successor that committed at the last moment was stopped"
elif ! kill -0 "$UPGRADE_PID" 2>/dev/null; then
    upgrade_case_fail "a successor that committed at the last moment was signalled"
else
    mv "$STATE_DIR/upgrade-status" "$STATE_DIR/status-target"
    ln -s "$STATE_DIR/status-target" "$STATE_DIR/upgrade-status"
    if [ -n "$(upgrade_successor_phase)" ]; then
        upgrade_case_fail "a symlinked status file was followed by the root-run installer"
    elif ! stop_uncommitted_upgrade_server || { sleep 0.2; ! pid_has_exited "$UPGRADE_PID"; }; then
        upgrade_case_fail "a successor that never took over was left running"
    else
        echo "PASS: only a successor that never took over is ever signalled"
    fi
fi
upgrade_case_end

# ── The updater's defer flag does not outlive the upgrade it was for ─────
# The in-app updater leaves `update-defer-cold-restart` before it runs dpkg
# and removes it afterwards — but it is the old server, which exits on the
# ACK before dpkg returns. The flag then stayed behind after every successful
# in-app update, and the next failed handoff from a terminal was deferred to
# an update prompt nobody was showing.
upgrade_case_begin 'printf "committed %s\n" "$$" > "$STATUS"; printf "ready %s\n" "$$" > "$STATUS"; exec sleep 60'
: > "$DEFER_COLD_RESTART_FLAG"
upgrade_case_run
if [ "$SERVER_READY" != "1" ] || ! upgrade_case_said "hot-reloaded successfully"; then
    upgrade_case_fail "the defer flag changed the outcome of a successful hot-reload"
elif [ -e "$DEFER_COLD_RESTART_FLAG" ] || [ -e "$RESTART_REQUIRED_FLAG" ]; then
    upgrade_case_fail "a successful hot-reload left the updater's defer flag behind"
else
    echo "PASS: successful hot-reload removes the updater's defer flag"
fi
upgrade_case_end

upgrade_case_begin 'exit 1'
upgrade_case_stop_old_server
: > "$DEFER_COLD_RESTART_FLAG"
upgrade_case_run
if [ "$SERVER_COLD_RESTARTED" != "1" ] || [ -e "$DEFER_COLD_RESTART_FLAG" ]; then
    upgrade_case_fail "a cold restart with no old server left the updater's defer flag behind"
else
    echo "PASS: cold restart with no old server removes the updater's defer flag"
fi
upgrade_case_end

# ── A successor held up by the old server is unblocked, then judged ──────
# After its ACK the successor waits for the old server's singleton lock. An
# old server that never lets go (wedged in teardown) keeps it at `committed`
# for ever, and the only thing that frees it is retiring that old server.
# These stand-ins turn ready only once the old server is gone, as a successor
# blocked on that lock does; the old server here is really retired, by its
# captured identity.
held_up_successor='printf "committed %s\n" "$$" > "$STATUS"
while kill -0 "$SCRIBE_FIXTURE_OLD_PID" 2>/dev/null &&
      ! grep -q "^State:[[:space:]]*Z" "/proc/$SCRIBE_FIXTURE_OLD_PID/status" 2>/dev/null; do
    sleep 0.2
done
printf "ready %s\n" "$$" > "$STATUS"
exec sleep 60'
upgrade_case_capture_old_server() {
    export SCRIBE_FIXTURE_OLD_PID="$old_server_pid"
    ORIGINAL_SERVER_RECORDS=("${old_server_pid}:$(awk '{print $22}' "/proc/$old_server_pid/stat"):$(sha256sum "/proc/$old_server_pid/exe" | cut -d' ' -f1)")
    retire_for_real=1
}

# The wait used to run its full 300 s first and retire the old server only
# afterwards: every terminal frozen for five minutes, then a degraded report
# for a successor that was ready milliseconds later. Now the old server is
# retired once `committed` has held for the grace period, and the wait goes
# on to see the successor ready.
upgrade_case_begin "$held_up_successor"
upgrade_case_capture_old_server
HOT_RELOAD_PREDECESSOR_GRACE_SECS=2
HOT_RELOAD_RESTORE_TIMEOUT_SECS=120
held_up_started=$SECONDS
upgrade_case_run
held_up_elapsed=$((SECONDS - held_up_started))
if [ "$SERVER_READY" != "1" ] || [ "$SERVER_STILL_RESTORING" != "0" ] || \
   ! upgrade_case_said "hot-reloaded successfully"; then
    upgrade_case_fail "a successor held up by the old server was not seen ready after the old server was retired"
elif [ "$held_up_elapsed" -ge 40 ]; then
    upgrade_case_fail "retiring the old server that held the successor up took ${held_up_elapsed} s"
elif ! upgrade_case_said "retiring it" || ! upgrade_case_called "systemctl stop --no-block scribe-server" || \
     ! pid_has_exited "$old_server_pid"; then
    upgrade_case_fail "the old server holding the successor up was not retired during the wait"
elif [ "$(grep -c '^retire ' "$upgrade_calls")" -ne 1 ]; then
    upgrade_case_fail "the old server was retired more than once"
elif ! kill -0 "$UPGRADE_PID" 2>/dev/null || upgrade_case_called "cold_restart_server" || \
     ! upgrade_case_called "launch_user_binary $CLIENT_BIN_PATH" || \
     [ "$WORKSPACE_NOTES_CLEANUP_SAFE" != "1" ]; then
    upgrade_case_fail "the unblocked successor was disturbed, or its clients were not relaunched"
else
    echo "PASS: old server holding the successor up is retired after the grace period and the upgrade completes (${held_up_elapsed} s)"
fi
upgrade_case_end

# When the wait runs out before the grace period, the old server is retired
# at the end as before — and the outcome is looked at once more, so a
# successor that is ready a moment later is not reported as degraded and its
# clients are relaunched.
upgrade_case_begin "$held_up_successor"
upgrade_case_capture_old_server
upgrade_case_run
if [ "$SERVER_READY" != "1" ] || [ "$SERVER_STILL_RESTORING" != "0" ] || \
   ! upgrade_case_said "hot-reloaded successfully" || upgrade_case_said "It was left running"; then
    upgrade_case_fail "a successor that became ready once the old server was retired was reported as degraded"
elif ! pid_has_exited "$old_server_pid" || ! kill -0 "$UPGRADE_PID" 2>/dev/null || \
     upgrade_case_called "cold_restart_server"; then
    upgrade_case_fail "the final retirement did not retire the old server, or disturbed the successor"
elif ! upgrade_case_called "launch_user_binary $CLIENT_BIN_PATH" || [ -e "$STATE_DIR/upgrade-client-pids" ]; then
    upgrade_case_fail "the clients of a successor promoted to ready were not relaunched"
else
    echo "PASS: outcome is looked at again after the old server is retired, and promoted to ready"
fi
upgrade_case_end
unset SCRIBE_FIXTURE_OLD_PID

# ── Stopping a successor: look, freeze, look again, then decide ──────────
# `kill` is wrapped so each case sees the signals in order, and can make a
# commit land in the gap the old code left open: after the last look and
# before the signal.
upgrade_signals=""
commit_on_stop=""
kill() {
    printf '%s\n' "$*" >> "$upgrade_signals"
    if [ "$1" = "-STOP" ] && [ -n "$commit_on_stop" ]; then
        printf '%s %s\n' "$commit_on_stop" "$2" > "$STATE_DIR/upgrade-status"
    fi
    builtin kill "$@"
}
upgrade_signals_sent() {
    grep -v '^-0 ' "$upgrade_signals" | cut -d' ' -f1 | tr '\n' ' '
}
upgrade_stop_begin() {
    upgrade_case_begin 'exit 0'
    upgrade_signals="$upgrade_case_dir/signals"
    : > "$upgrade_signals"
    UPGRADE_LOG="$STATE_DIR/upgrade.log"
    : > "$UPGRADE_LOG"
    # Not a job of this shell, so its SIGKILL is not announced on stderr.
    UPGRADE_PID="$(sh -c 'sleep 60 >/dev/null 2>&1 & echo $!')"
    read_upgrade_birth || exit 1
    UPGRADE_START_TIME="$UPGRADE_BIRTH"
    wait_for_exec "$UPGRADE_PID"
}

# Nothing to its name before or after the freeze: it never sent an ACK, so it
# is killed, and with SIGKILL because a stopped process acts on nothing else.
upgrade_stop_begin
commit_on_stop=""
stop_uncommitted_upgrade_server
stop_status=$?
sleep 0.2
if [ "$stop_status" -ne 0 ] || ! pid_has_exited "$UPGRADE_PID"; then
    upgrade_case_fail "an uncommitted successor was not stopped (returned ${stop_status})"
elif [ "$(upgrade_signals_sent)" != "-STOP -KILL " ]; then
    upgrade_case_fail "an uncommitted successor was signalled '$(upgrade_signals_sent)', not frozen and then killed"
else
    echo "PASS: uncommitted successor is frozen, looked at again, and only then killed"
fi
upgrade_case_end

# The marker lands after the last look and before the signal — the window in
# which the old code sent SIGTERM to a successor whose status already read
# committed. Frozen, it is seen, and the successor is let go on unharmed.
for commit_on_stop in committing committed; do
    upgrade_stop_begin
    stop_uncommitted_upgrade_server
    stop_status=$?
    read -r successor_stat < "/proc/$UPGRADE_PID/stat" 2>/dev/null
    successor_state="${successor_stat##*) }"
    if [ "$stop_status" -ne 1 ] || ! builtin kill -0 "$UPGRADE_PID" 2>/dev/null; then
        upgrade_case_fail "a successor that reached '${commit_on_stop}' during the stop was not spared"
    elif [ "$(upgrade_signals_sent)" != "-STOP -CONT " ]; then
        upgrade_case_fail "a successor that reached '${commit_on_stop}' was signalled '$(upgrade_signals_sent)'"
    elif [ "${successor_state%% *}" = "T" ]; then
        upgrade_case_fail "a spared successor was left stopped"
    else
        echo "PASS: successor that reaches '${commit_on_stop}' as it is being stopped is resumed, not killed"
    fi
    upgrade_case_end
done
commit_on_stop=""

# The successor can exit and its PID go to another process at any point: while
# the log is read, or once it is frozen. Nothing more is sent to that PID.
eval "real_$(declare -f read_upgrade_birth)"
eval "real_$(declare -f upgrade_log_phase)"
read_upgrade_birth() {
    real_read_upgrade_birth || return $?
    [ ! -e "$upgrade_case_dir/reused" ] || UPGRADE_BIRTH="reused"
}
upgrade_log_phase() {
    [ "$reused_during" = "$(upgrade_signals_sent)" ] && : > "$upgrade_case_dir/reused"
    real_upgrade_log_phase
}
for reused_during in "" "-STOP "; do
    upgrade_stop_begin
    stop_uncommitted_upgrade_server
    stop_status=$?
    if [ ! -e "$upgrade_case_dir/reused" ]; then
        upgrade_case_fail "the fixture never reused the PID after '${reused_during}'"
    elif [ "$(upgrade_signals_sent)" != "$reused_during" ] || [ "$stop_status" -ne 0 ]; then
        upgrade_case_fail "a reused PID was sent '$(upgrade_signals_sent)' (returned ${stop_status})"
    else
        echo "PASS: PID reused after '${reused_during}' is sent nothing more"
    fi
    builtin kill -KILL "$UPGRADE_PID" 2>/dev/null
    upgrade_case_end
done
eval "$(declare -f real_read_upgrade_birth | sed '1s/^real_//')"
eval "$(declare -f real_upgrade_log_phase | sed '1s/^real_//')"

# A handoff that begins at the very end of the window is not stopped — and is
# not written off either. It used to be declared "still restoring" on the
# spot; now it gets the same wait as any other successor, and this one is
# ready within it.
upgrade_case_begin 'while [ ! -e "$STATUS" ]; do sleep 0.2; done
sleep 0.5
printf "ready %s\n" "$$" > "$STATUS"
exec sleep 60'
upgrade_signals="$upgrade_case_dir/signals"
: > "$upgrade_signals"
commit_on_stop="committed"
upgrade_case_run
commit_on_stop=""
if [ "$(upgrade_signals_sent)" != "-STOP -CONT " ]; then
    upgrade_case_fail "a successor that committed at the last moment was signalled '$(upgrade_signals_sent)'"
elif [ "$SERVER_READY" != "1" ] || [ "$SERVER_STILL_RESTORING" != "0" ] || \
     ! upgrade_case_said "hot-reloaded successfully"; then
    upgrade_case_fail "a successor that committed at the last moment was written off without being waited for"
elif ! upgrade_case_called "retire 50 fixture-record" || \
     ! upgrade_case_called "launch_user_binary $CLIENT_BIN_PATH"; then
    upgrade_case_fail "a last-moment hot-reload skipped predecessor retirement or the client relaunch"
else
    echo "PASS: successor that commits at the last moment is waited for and ends as a normal hot-reload"
fi
upgrade_case_end
unset -f kill

# `committing` is written before the ACK, so it means "do not signal me" and
# nothing more: the old server may still own every session. A successor stuck
# there is left running, and nothing retires the old server or records the
# new runtime generation on its word. The in-app updater is that old server: it
# is told that the takeover is unconfirmed, and is not told to offer a cold
# restart, which would close every session.
upgrade_case_begin 'printf "committing %s\n" "$$" > "$STATUS"; exec sleep 60'
: > "$DEFER_COLD_RESTART_FLAG"
upgrade_case_run
if ! kill -0 "$UPGRADE_PID" 2>/dev/null || upgrade_case_called "cold_restart_server"; then
    upgrade_case_fail "a successor about to send its ACK was stopped or cold-restarted over"
elif upgrade_case_called "retire" || upgrade_case_called "systemctl stop" || \
     ! kill -0 "$old_server_pid" 2>/dev/null; then
    upgrade_case_fail "the old server was retired before the successor's ACK was known to be sent"
elif [ -e "$SERVER_RUNTIME_GENERATION_FILE" ] || [ "$WORKSPACE_NOTES_CLEANUP_SAFE" = "1" ]; then
    upgrade_case_fail "an unacknowledged handoff recorded the new runtime generation or opened the cleanup gate"
elif [ "$SERVER_STILL_RESTORING" != "1" ] || ! upgrade_case_said "began taking over"; then
    upgrade_case_fail "a successor about to send its ACK was not reported as left running"
elif [ ! -e "$TAKEOVER_UNCONFIRMED_FLAG" ] || [ -e "$RESTART_REQUIRED_FLAG" ] || \
     [ -e "$DEFER_COLD_RESTART_FLAG" ]; then
    upgrade_case_fail "the updater was not told that the takeover is unconfirmed"
else
    echo "PASS: successor that has only announced its ACK is left running and retires nothing"
fi
upgrade_case_end

# An ACK that fails after the marker ends in the successor exiting, and a
# dead successor is the cold-restart outcome whatever its last word was.
upgrade_case_begin 'printf "committing %s\n" "$$" > "$STATUS"; exit 1'
upgrade_case_stop_old_server
upgrade_case_run
if [ "$SERVER_COLD_RESTARTED" != "1" ] || ! upgrade_case_called "cold_restart_server" || \
   upgrade_case_called "systemctl stop"; then
    upgrade_case_fail "a successor that died before its ACK was not replaced by a cold restart"
else
    echo "PASS: successor that dies after announcing its ACK is replaced by a cold restart"
fi
upgrade_case_end

if [ "$failures" -gt 0 ]; then
    echo "${failures} postinst regression test(s) failed."
    exit 1
fi
echo "All postinst regression tests passed."
exit 0
