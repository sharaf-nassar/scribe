#!/bin/bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe e2e container (use just e2e-func / e2e-visual)." >&2; exit 99; }
# e2e-timeout: 120
set -euo pipefail

# The Program Resume Protocol (OSC 7577) end to end against a real server: a
# pane is handed a token, a program in it reports its resume command with that
# token, and a later create replays the command only if policy trusts it.
PI_RECORD=/tmp/pi-invocation.txt
EXPECTED=/tmp/resume-expected.txt
ACTUAL=/tmp/resume-actual.txt
PWNED=/tmp/resume-pwned
WORK=/tmp/resume-work

rm -f "$PI_RECORD" "$PWNED"
mkdir -p "$WORK" "$HOME/.config/scribe"
# The container runs the server as root, where the protocol is off unless the
# user opts in. Start the server with that permission already applied.
scribe-test daemon stop
scribe-test server stop
printf '[terminal.program_resume]\nallow_root = true\n' > "$HOME/.config/scribe/config.toml"
scribe-test server start
scribe-test daemon start
printf '%s\n' 'export PATH="/tests/bin:$PATH"' >> "$HOME/.bashrc"

fail() { echo "FAIL: $*"; exit 1; }

# Poll the resume command the server last reported for a session until it
# equals the expected text (empty for "none").
wait_for_resume() {
    local session="$1" expected="$2" attempt=0
    while [ "$attempt" -lt 100 ]; do
        RESUME=$(scribe-test session resume-program "$session")
        [ "$RESUME" = "$expected" ] && return 0
        attempt=$((attempt + 1))
        sleep 0.1
    done
    return 1
}

wait_for_pi_record() {
    local attempt=0
    while [ "$attempt" -lt 100 ]; do
        [ -f "$PI_RECORD" ] && return 0
        attempt=$((attempt + 1))
        sleep 0.1
    done
    return 1
}

# ── Phase 1: every pane gets its own token ───────────────────────────────────
PANE=$(scribe-test session create --cwd "$WORK")
scribe-test send "$PANE" 'echo "token-length=${#OSC7577_TOKEN}"\n'
scribe-test wait-output "$PANE" "token-length=64"
OTHER=$(scribe-test session create --cwd "$WORK")
scribe-test send "$PANE" 'printf %s "$OSC7577_TOKEN" > /tmp/resume-token-a\n'
scribe-test send "$OTHER" 'printf %s "$OSC7577_TOKEN" > /tmp/resume-token-b; echo wrote-b\n'
scribe-test wait-output "$OTHER" "wrote-b"
scribe-test wait-idle "$PANE" --ms 200
cmp -s /tmp/resume-token-a /tmp/resume-token-b && fail "two panes share one token"
echo "PHASE 1 PASS: each pane has its own 64-character token"

# ── Phase 2: a report made with the token becomes the session's record ───────
# No `cwd` key is sent, so the record takes the reporting process's directory.
scribe-test send "$PANE" "osc7577-report pi --session 'a b' ''\n"
wait_for_resume "$PANE" "$(printf '%s\n' "cwd=$WORK" pi --session 'a b' '')" \
    || fail "the report never became the session's resume command: $RESUME"
echo "PHASE 2 PASS: a verified report reached the client with its arguments intact"

# ── Phase 3: the record does not outlive its owner ───────────────────────────
# The reporter exits without sending `clear`; the server notices on its own.
scribe-test send "$PANE" '\x03'
wait_for_resume "$PANE" "" || fail "the record outlived its owner: $RESUME"
echo "PHASE 3 PASS: the record was dropped after its owner exited"

# ── Phase 4: a report made without the pane's token is ignored ───────────────
# Anything can print the escape sequence; only the token makes it a record.
scribe-test send "$PANE" "OSC7577_TOKEN=forged-token-000000000000 osc7577-report sh -c 'touch $PWNED'\n"
scribe-test wait-idle "$PANE" --ms 1000
wait_for_resume "$PANE" "" || fail "a forged report became a record: $RESUME"
scribe-test send "$PANE" '\x03'
echo "PHASE 4 PASS: a report with another token changed nothing"

# ── Phase 5: a trusted command is replayed as data ───────────────────────────
# This is the create a cold restart sends. `pi --session <id>` is trusted by
# default, and the argument with a space must arrive as one argument.
rm -f "$PI_RECORD"
RESUMED=$(scribe-test session create --cwd "$WORK" \
    --resume-argv pi --resume-argv --session --resume-argv 'a $(touch /tmp/resume-pwned) b')
wait_for_pi_record || fail "the trusted resume command never reached the pi stub"
printf '%s\n' '--session' 'a $(touch /tmp/resume-pwned) b' '--ENV--' > "$EXPECTED"
sed -n '1,3p' "$PI_RECORD" > "$ACTUAL"
cmp -s "$EXPECTED" "$ACTUAL" || fail "pi stub argv was $(tr '\n' '|' < "$ACTUAL")"
[ -e "$PWNED" ] && fail "an argument was evaluated as shell source"
grep -q '^OSC7577_TOKEN=.' "$PI_RECORD" || fail "the resumed program was given no token"
pkill -TERM -f '/tests/bin/pi' || true
scribe-test assert-exit "$RESUMED" 0 --timeout 10000 || fail "the tab outlived the resumed program"
echo "PHASE 5 PASS: a trusted resume command ran with its arguments untouched"

# ── Phase 6: an untrusted command is not run at all ──────────────────────────
rm -f "$PI_RECORD"
REFUSED=$(scribe-test session create --cwd "$WORK" \
    --resume-argv sh --resume-argv -c --resume-argv "touch $PWNED")
scribe-test send "$REFUSED" 'echo "plain-shell-$((40 + 2))"\n'
scribe-test wait-output "$REFUSED" "plain-shell-42"
[ -e "$PWNED" ] && fail "an untrusted resume command was run"
# One more argument than the default rule allows is a different command.
FLAGGED=$(scribe-test session create --cwd "$WORK" \
    --resume-argv pi --resume-argv --session --resume-argv id --resume-argv --no-extensions)
scribe-test send "$FLAGGED" 'echo "plain-shell-$((50 + 2))"\n'
scribe-test wait-output "$FLAGGED" "plain-shell-52"
[ -f "$PI_RECORD" ] && fail "pi was started although its command was not trusted"
echo "PHASE 6 PASS: untrusted resume commands started a plain shell instead"

# Revoke the rule without announcing a config reload or reconnecting.
printf '[terminal.program_resume]\nallow_root = true\ntrust = []\n' > "$HOME/.config/scribe/config.toml"
REVOKED=$(scribe-test session create --cwd "$WORK" \
    --resume-argv pi --resume-argv --session --resume-argv 'a $(touch /tmp/resume-pwned) b')
scribe-test send "$REVOKED" 'echo "plain-shell-$((60 + 2))"\n'
scribe-test wait-output "$REVOKED" "plain-shell-62"
[ ! -f "$PI_RECORD" ] || fail "a previously trusted command ran after revocation"
echo "PHASE 7 PASS: on-disk revocation took effect before any watcher notification"

echo "PASS: program resume reports are verified, tracked, and replayed only when trusted"
