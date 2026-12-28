#!/bin/bash
[ "${SCRIBE_E2E_SANDBOX:-0}" = "1" ] || { echo "FATAL: this script only runs inside the scribe e2e container (use just e2e-func / e2e-visual)." >&2; exit 99; }
set -e

# @lat: [[test#Test Harness#E2E Functional Tests#Shared-Grid Debounce E2E]]
# In a shared window (feature 015, D3) a client `Resize` is an informational
# per-participant viewport report, not a direct grid-set: the server folds every
# attached viewport into the smallest-wins authoritative grid and applies it in
# batches. The first reports are batched for 50ms and later batches are spaced
# at least 250ms apart; a report only updates the pending size, so a continuous
# drag neither postpones the next batch nor buys an apply of its own. A drag
# reports continuously, so that pacing is what decides whether the shell pays a
# few SIGWINCHes or one per event.
#
# This test drives a drag that lasts several batch intervals. It pins the two
# halves the pacing owes: the drag costs the foreground process no more than
# one SIGWINCH per interval it spans, where one apply per report would cost
# sixteen, and the grid it lands on is the LAST reported size.
#
# The server used to wait for the reports to stop and apply once, and this
# script used to require exactly one SIGWINCH. A drag that never paused then
# never reflowed, so the server moved to the pacing above and the count here
# is a bound, not one.

ROWS=34
FINAL_COLS=78

# ── Phase 1: put the window in a shared mode ──────────────────────
# `SingleController` (the default) keeps the legacy controller-gated direct
# grid-set, where `Resize` never reaches the viewport path at all. The mode is
# snapshotted onto the share when the connection claims its window, so the
# config has to be in place before the harness daemon says Hello.
scribe-test daemon stop
scribe-test server stop
mkdir -p "$HOME/.config/scribe"
cat > "$HOME/.config/scribe/config.toml" <<'EOF'
[remote]
sharing_mode = "free_for_all"
EOF
scribe-test server start
scribe-test daemon start
echo "PHASE 1 PASS: server restarted with free-for-all sharing"

# ── Phase 2: a pane that counts its own SIGWINCHes ────────────────
SIBLING=$(scribe-test session create --cols 91 --rows 47)
scribe-test send "$SIBLING" "winch=0; trap 'winch=\$((winch+1))' WINCH\n"
scribe-test wait-idle "$SIBLING" --ms 500
PANE=$(scribe-test session create --cols 110 --rows "$ROWS")
scribe-test send "$PANE" "winch=0; trap 'winch=\$((winch+1))' WINCH\n"
scribe-test wait-idle "$PANE" --ms 500
echo "PHASE 2 PASS: pane armed at 110x${ROWS}"

# ── Phase 3: a drag that spans several batch intervals ────────────
# Reports stay closer together than the 250ms interval, so every batch folds
# several of them, and the drag as a whole runs several intervals long.
START_MS=$(($(date +%s%N) / 1000000))
for cols in 108 106 104 102 100 98 96 94 92 90 88 86 84 82 80 "$FINAL_COLS"; do
    scribe-test resize "$PANE" "$cols" "$ROWS"
    if [ "$cols" = 94 ]; then
        # Read the PTY halfway through, before a pause could fire a trailing timer.
        # 108 is the leading batch, which a server that only debounced sends too.
        scribe-test send "$PANE" "echo \"mid-drag rc=\$(stty size)\"\n"
        scribe-test wait-output "$PANE" "mid-drag rc=$ROWS (9[468]|10[0246])"
    fi
    sleep 0.05
done
ELAPSED_MS=$(($(date +%s%N) / 1000000 - START_MS))
echo "PHASE 3: 16 viewport reports spanned ${ELAPSED_MS}ms (batches are 250ms apart)"
if [ "$ELAPSED_MS" -le 250 ]; then
    echo "FAIL: the drag fit inside one batch interval; nothing was paced"
    exit 1
fi
# The first batch lands 50ms after the first report and each later one at
# least 250ms after the batch before it, the last no later than 250ms after
# the final report. That is at most one per started interval plus two.
MAX_APPLIES=$((ELAPSED_MS / 250 + 2))
if [ "$MAX_APPLIES" -ge 16 ]; then
    echo "FAIL: the drag ran so slowly (${ELAPSED_MS}ms) that paced applies and one per report look alike"
    exit 1
fi

# ── Phase 4: paced applies, ending at the last reported size ──────
# The pane judges its own count, since the harness can wait for output but
# not read a number out of it. The command's echo cannot satisfy the wait:
# it carries `$winch` where the output carries digits.
scribe-test wait-idle "$PANE" --ms 800
scribe-test send "$PANE" "echo \"drag winch=\$winch \$([ \$winch -ge 2 ] && [ \$winch -le $MAX_APPLIES ] && echo paced || echo UNPACED) rc=\$(stty size)\"\n"
scribe-test wait-output "$PANE" "drag winch=[0-9]+ paced rc=$ROWS $FINAL_COLS"
echo "PHASE 4 PASS: the drag cost at most $MAX_APPLIES applies and settled at ${FINAL_COLS}x${ROWS}"

# A focus change also reports one pane's size. No sibling should receive it.
scribe-test send "$SIBLING" "echo \"sibling winch=\$winch rc=\$(stty size)\"\n"
scribe-test wait-output "$SIBLING" "sibling winch=0 rc=47 91"
scribe-test session close "$SIBLING"
scribe-test session close "$PANE"
echo "PASS: viewport-report debounce test completed"
