#!/bin/bash
set -euo pipefail

export SCRIBE_E2E_SANDBOX=1
export PATH="/tests/bin:$PATH"

# >>> declared rig
# (This block is the same in entrypoint-func.sh and entrypoint-visual.sh;
# tools/check-e2e-rig.py fails when the two copies differ.)
#
# A test script declares the rig it needs in its own header comments, so every
# way of running it selects the same rig: its named recipe, the generic one, an
# aggregate, or a runner outside Docker.
#
#   # e2e-timeout: <seconds>   the script's time budget (read further down)
#   # e2e-env: NAME=VALUE      exported before anything below reads it;
#                              repeatable
#   # e2e-config: <file>       SCRIBE_EXTRA_CONFIG, read from <file> relative to
#                              the script's own directory
#   # e2e-docker: <arguments>  `docker run` arguments the rig needs (a
#                              capability, an extra mount). Not applied here:
#                              the script's own recipe passes them, and the
#                              generic recipes refuse to run it without them
#   # e2e-optional: NAME       the script reads NAME but also runs without it;
#                              only tools/check-e2e-rig.py reads this
#
# A value the caller passed wins over a declaration, so a recipe can still vary
# one knob (the HiDPI recipes do). A variable that merely holds a default the
# image bakes in (E2E_IMAGE_DEFAULTS) does not count as passed.
E2E_IMAGE_DEFAULTS="SCRIBE_DISABLE_ANIMATIONS=1"
apply_declared_rig() {
    local script="$1" line name value config
    [ -r "$script" ] || return 0
    while IFS= read -r line; do
        line="${line%"${line##*[![:space:]]}"}"
        name="${line%%=*}"
        value="${line#*=}"
        [[ "$line" == *=* && "$name" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] || continue
        if [ -z "${!name+set}" ] || [[ " $E2E_IMAGE_DEFAULTS " == *" $name=${!name} "* ]]; then
            export "$name=$value"
        fi
    done < <(sed -n 's/^# e2e-env:[[:space:]]*//p' "$script")
    config=$(sed -n 's/^# e2e-config:[[:space:]]*//p' "$script")
    config="${config%%$'\n'*}"
    config="${config%"${config##*[![:space:]]}"}"
    if [ -n "$config" ] && [ -z "${SCRIBE_EXTRA_CONFIG+set}" ]; then
        SCRIBE_EXTRA_CONFIG=$(cat "$(dirname "$script")/$config")
        export SCRIBE_EXTRA_CONFIG
    fi
}
apply_declared_rig "${1:-}"
# <<< declared rig

# Start a session D-Bus and an unlocked gnome-keyring, then re-exec.
#
# Env-envelope DEKs are sealed through Secret Service on Linux. Keep the
# fixture opt-in so functional tests that do not need a keyring retain the
# lighter startup path.
start_session_keyring() {
    if [ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ]; then
        return 0
    fi
    export $(dbus-launch)
    # `--unlock` reads the (empty) password on stdin and prints the environment
    # of the daemon it started; only the secrets component is needed.
    eval "$(printf '\n' | gnome-keyring-daemon --unlock --components=secrets)"
    export GNOME_KEYRING_CONTROL
}

cleanup() {
    scribe-test daemon stop || true
    scribe-test server stop || true
    # The bind-mounted /output is the caller's ./test-output. This container is
    # root under the default profile, so anything it writes there comes back
    # root-owned and strands the directory in the caller's checkout — enough to
    # fail `git worktree remove`. Hand the tree back before exiting. Under the
    # hardened profile the container is already the caller's uid and the chown
    # is a harmless no-op.
    if [ -n "${HOST_UID:-}" ]; then
        chown -R "$HOST_UID:${HOST_GID:-$HOST_UID}" /output 2>/dev/null || true
    fi
}
trap cleanup EXIT

UID_DIR="/run/user/$(id -u)/scribe"
mkdir -p "$UID_DIR"
chmod 700 "$UID_DIR"

# Ensure config directory exists so the file watcher can be initialised.
mkdir -p "${HOME}/.config/scribe"

if [ "${SCRIBE_KEYRING:-0}" = "1" ]; then
    start_session_keyring
fi

scribe-test server start
scribe-test daemon start

SESSION=$(scribe-test session create)
export SESSION

# The script's declared budget (see "declared rig" above). An explicit
# TEST_TIMEOUT from the caller still wins.
DECLARED_TIMEOUT=$(sed -n 's/^# e2e-timeout: *\([0-9][0-9]*\).*/\1/p' "${1:-/dev/null}" 2>/dev/null | head -1 || true)

EXIT_CODE=0
timeout "${TEST_TIMEOUT:-${DECLARED_TIMEOUT:-30}}" "$1" 2>&1 | tee /output/result.log || EXIT_CODE=$?

exit $EXIT_CODE
