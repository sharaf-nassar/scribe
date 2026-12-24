# Maintainability and stability audit (December 2026)

A systematic audit of the whole repository for simplifications and refactors
that improve long-term maintainability and stability, followed by the fixes.
The audit produced 160 findings; 158 survived an independent attempt to refute
them, and this branch addresses all of them. Review of the fixes turned up
further defects that were not in the audit, including several on trust
boundaries; those are fixed here too and listed
[separately](#defects-found-beyond-the-audit).

- Base commit: `872925f5` (tag `v0.3.4`). Branch: `llm/great-fermi-akieic`,
  324 commits of code and tests over the base, plus this report.
- Findings register: [`findings/`](findings/README.md), one file per audited
  scope, with a status for every finding.
- Two sections need the owner:
  [decisions this work could not make](#decisions-for-the-owner) and
  [what a person still has to check](#what-a-person-still-has-to-check).

## Outcome

| | At the base | On this branch |
|---|---|---|
| Automated tests (`#[test]` and friends) | 1,936 | 2,524 |
| `cargo test --workspace` | 1 failure in this container | 2,497 passed, 0 failed |
| Installer regression cases | 24, run in no pipeline | 65, run in CI |
| `lat check` errors | 28 | 0 |
| CI Quality jobs | 4 | 8, plus a weekly advisory check |
| Lint suppressions on the allowlist | 12 | 11 |
| Output lost across a hot upgrade under load | 988 to 4,130 lines in 9 of 11 runs | contiguous in 30 of 30 runs at the final tip |

The last row is the headline. Sessions surviving an upgrade is the product's
defining promise, and at the base a pane that was printing during an upgrade
lost output almost every time. A new end-to-end test
(`tests/e2e/func/upgrade-output-continuity.sh`) measures it.

What did **not** improve much is the size of the two largest files:

| File | Production lines, base | Now | Inline test lines, base | Now |
|---|---|---|---|---|
| `crates/scribe-client/src/main.rs` | 21,735 | 22,755 | 3,749 | 7,167 |
| `crates/scribe-server/src/ipc_server.rs` | 15,645 | 13,985 | 6,141 | 7,362, plus 6,175 in `ipc_server/tests/` |
| `crates/scribe-common/src/protocol.rs` | 5,256 (46% tests) | 2,233, tests in `protocol/tests/` | | |

State that used to be shared by convention now has one owner in many places
(`TerminalView` went from 117 fields to 99, `Shared` from 43 to 38, and
`ipc_server/` from 6 modules to 16). But in `main.rs` the fixes added more
code than the extractions removed, and `ipc_server.rs` is smaller mainly
because the remote transports moved to their own module. Splitting both files
further is the largest piece of structural work still open; see
[what remains](#what-remains).

## Decisions for the owner

Each of these is a place where the work had to choose a behaviour. The choice
made is stated first; change it if it is not what you want.

**Trust boundaries and remote access**

1. **A server that cannot apply `config.toml` starts on restricted settings
   instead of refusing to start.** Clipboard, images, remote access, the agent
   API and update checks are off; shell integration stays on and new sessions
   get 10,000 lines of scrollback. A user who reaches the machine only
   remotely is locked out until the file is fixed locally. The client does the
   same for the policies it enforces (paste confirmation and the clipboard
   focus gate stay on) and shows a persistent status-bar warning.
2. **`ConfigReloaded`, `CheckForUpdates`, `ListReleases` and the keystore
   probe are now local-only**, and thirteen window-control frames are refused
   from a peer that is no longer a member of its window.
3. **A remote controller's "always" on a clipboard prompt is remembered for
   that device only.** It applies to requests addressed to that device, for
   the life of the session and across its reconnects, and is ignored once the
   owner or another device controls the window. It never changes the
   session's own policy. The owner's own "always" reloads the config, which
   clears every device's record. Answering "always" in a remote window no
   longer writes the answering machine's own `config.toml`; see
   [below](#defects-found-beyond-the-audit).
4. **Remote peers can neither list nor attach a session that no window owns.**
   Local clients still can; that is how sessions restored by a handoff are
   adopted.
5. **Local share-joiners stay attached when a share switches to single
   control or its owner leaves.** The spec (015, FR-017) names remote
   participants only, and the visual test rig depends on it. They cannot type
   and get no new sink, but they keep receiving output.
6. **The trust store refuses writes when it could not be read**, where the
   alternative was to rename the unreadable file aside and start empty.
7. **An emptied `config.toml` is applied as the defaults only after it has
   stayed empty for 1.5 seconds**, so a save caught mid-write never switches
   policy.

**Terminal behaviour**

8. **An interrupt key discards typing queued behind a blocked write only when
   the terminal's own modes say the kernel would flush** (ISIG set, NOFLSH
   clear, the byte is VINTR, VQUIT or VSUSP, and it does not follow Ctrl+V).
9. **Kitty graphics replies are sent only for commands that name an image**,
   following Kitty; the frozen image contract's literal wording is "unless
   quiet". Images the application cannot name are freed when their last
   placement goes.
10. **A key release reaches the terminal only if that key's press did.** This
    stops releases leaking from the find box, dialogs and the Beads editor to
    programs that ask for release reporting. GPUI exposes no key code, so keys
    are paired by name, and a key whose name changes between press and release
    can lose its release. One such case is paired: with exactly one key held,
    a US shifted symbol and its unshifted glyph count as the same key
    (Shift+1 with Shift released first). Still dropped: a shifted symbol
    released while a second key is held, glyphs a non-US layout puts on
    Shift, third-level glyphs, and keypad keys across Num Lock.
11. **Prompt marks are counted exactly through a full scrollback ring, at a
    cost.** Before this work, output through a full ring left prompt marks on
    the wrong rows. Plain output parses at the same speed as before. A
    synchronized update that scrolls more than about a thousand rows costs
    about 2.4 times as much on that path (roughly 3 ms instead of 1.2 ms per
    64 KB update, optimized build, loaded machine). Exact counting is capped
    at 2,560 rows per update; beyond that the marks are retired, and an
    update built to exceed the cap parses about 5 to 10 times slower than
    plain output. Lowering `SYNC_REPLAY_HEADROOM` from 2,048 to 488 should
    remove the extra cost and keep counting exact up to 1,000 rows per
    update; that setting was not benchmarked.
12. **Shells started by the server inherit its raised open-file limit**, and
    the session cap is 253 where it was nominally 256, because the cap is now
    backed by an open-file budget.
13. **A handoff freezes pane output for the whole exchange**, up to about 64
    seconds if an attempt stalls. That is the price of losing none of it.

**Things found unwired or stale**

14. Four client features exist in code and are connected to nothing: drag
    selection autoscroll (`edge_scroll_delta`), the tab attention flash, the
    pane title pill and `AiStateTracker::needs_animation`. Wire them or delete
    them. `appearance.scrollbar_width` has a settings control and no effect.
15. The `cognitive_complexity` lint is off; 268 functions exceed its default
    threshold. Enabling it is a project in itself.
16. `Hello` and `Welcome` could become named structs only with an allowlist
    entry for `struct_excessive_bools`. They stay enum variants, with
    constructors for tests.
17. Six compatibility shims are now listed with what would end each one
    (`lat.md/protocol.md`, "Local Compatibility Shims"). Retiring any of them
    needs you to set a floor version; the handshake now carries a protocol
    generation to make that possible, and nothing is refused on it today.
18. Six advisory ignores in `deny.toml` are past their review date. Four have
    no upstream fix (`ttf-parser`, `paste`, `rustybuzz`, `proc-macro-error2`,
    all brought in by GPUI or `netdev`). The two for `quick-xml` are fixed in
    0.41, which needs a manifest bump and API changes; the file's stated
    reason for ignoring them (no path parses untrusted input) is not
    accurate, because the client parses release-note HTML with that crate.
    The phone app's own lockfile is outside `deny.toml` and holds an `anyhow`
    below its advisory's fix and a yanked crate.
19. The Beads Flow band pads both sides with 14 px; the mock contract says the
    right side is 10. The contract test records the mismatch as an exception.
    One of the two is wrong.
20. `func/upgrade-output-continuity.sh` is not in the PR-blocking list in
    `.github/workflows/e2e.yml`. It should be: it is the only end-to-end
    check of a handoff with output in flight, it takes about 15 seconds, and
    it passed 30 of 30 here. It was left out because it has never run in the
    project's Docker CI, and on a very slow host it reports INCONCLUSIVE,
    which counts as a failure. Add `just e2e-func
    func/upgrade-output-continuity.sh` to "Run functional smoke" after one
    green nightly.
21. `CONTRIBUTING.md` requires `Signed-off-by`. The commits on this branch do
    not carry one, because that line is a personal certification; add it when
    you take the branch.

## What a person still has to check

The audit ran in a Linux container with no display server of its own, no
Docker daemon, no systemd session, no macOS and no Wayland compositor. A
native harness ran the E2E scripts under Xvfb with software Vulkan, which
covers a great deal, but not these:

**On macOS** (nothing macOS-only could be compiled)

- The branch builds. The macOS-only edits are: `macos_proc.rs` moved to
  `scribe-common` (verbatim), the client's `LaunchdHost` cold-restart path,
  the hook-setup stamp, the late handoff ACK branch, and the client mode
  dispatch for the launchd and relay helpers.
- First launch of an updated packaged app runs both AI-hook setup scripts
  once and leaves `hook-setup-{claude,codex}.stamp`; the second launch runs
  neither.
- `cargo test -p scribe-test -- --ignored` (17 probes are ignored off Linux
  until one green Mac run).

**A real Debian upgrade** (`dpkg -i` under systemd, with `sudo`)

- The installer harness runs as one user, so every "as the user" branch and
  "as root" branch coincide there. Upgrade from 0.3.4 with terminals open and
  printing; confirm sessions survive, clients relaunch, and nothing is left
  under `/run/<app>-upgrade/`.
- A predecessor that will not exit: the successor should be serving within
  about 20 seconds, not 300.

**On Wayland**

- Hold the left button on a selection or in a mouse-reporting program, click
  another button, keep dragging. The gesture should continue until the left
  button comes up. Wayland reports one "a button is pressed" state for all
  buttons; the code now ignores it once any button has been released during
  a hold. That was read from the platform source, not observed.
- Launch a helper mode (`--finish-update-restart`) and confirm no window
  flashes; helper modes no longer run the decoration probe.

**By hand in the running app**

- Beads board: Tab through lane tabs, rows and Flow nodes, including onto an
  off-screen Flow node; unfold a pick row and a comment in the detail panel.
  The Beads E2E scripts cannot paint in this container.
- Compose text with ibus or fcitx in a pane with the split-scroll pin up
  while scrolled back.
- Settings: resize the standalone settings window, quit it with the Quit
  shortcut, relaunch; it should reopen at the new size.
- Remote: flip a shared window to single control with a guest attached and
  attaching; the guest should see why it lost the window and receive nothing
  further.

**In CI**

- The four workflows changed here need one real run: `quality.yml` (new
  formatting, hygiene, installer and fish jobs), `mobile.yml` (generator
  freshness, Rust lints), the new weekly `advisories.yml`, and the E2E
  workflow with rig headers now read from each script.
- Four PR-blocking E2E scripts fail in the native harness on the base commit
  as well (`visual/titlebar`, `visual/workspace-drag-tearout`, both
  `beads-board` scripts), while the project's own E2E run on the base was
  green. That points at the harness environment, not the branch, but it means
  those four have not validated this work. Twelve more scripts also fail in
  the harness; all sixteen are
  [listed with their assertions](#e2e-scripts-that-fail-in-the-audit-harness).

## How the audit was run

1. **Method first.** Two research passes produced a rubric before any code was
   read: which lenses pay off on a codebase of this shape, what evidence a
   finding must carry, and which classes of finding to reject (style, "the
   file is long", speculative abstraction, rewriting stable code nobody
   touches).
2. **Measure before reading.** Churn, fix-commit density, co-change pairs,
   function-level churn inside the two largest files, size trend, a clone
   detector and per-crate counts of concurrency and error-handling signals.
3. **25 scoped auditors.** 18 by subsystem and 7 cross-cutting lenses (async
   stability, wire and persistence evolution, errors and types, duplication
   and drift, dead weight, platform divergence, test harness). Each returned
   at most 8 findings with file:line evidence, a mechanism, a receipt from
   history and the smallest concrete fix.
4. **Adversarial verification.** A second reviewer re-read the code behind
   every finding with instructions to refute it, correct its facts and stress
   the proposed fix. Where the two disagree, the reviewer's corrections win.
5. **Implementation in packages.** One commit per finding. Bug fixes carry a
   regression test where a seam exists; refactors keep existing tests
   unmodified.
6. **Independent review of every risky package**, by a reviewer who had not
   seen the implementer's reasoning, followed by fixes and, for
   trust-boundary and concurrency changes, a second and third round.
7. **Gates on every integration**: the ratchets, `cargo fmt --check`,
   `cargo clippy --workspace --all-targets --all-features -- -D warnings`,
   `cargo test --workspace`, the installer harness, the E2E rig check, the
   GPUI fork check and `lat check`.

| Verifier verdict | Findings |
|---|---|
| Confirmed | 114 |
| Partially confirmed (real, but narrower or with a better fix) | 44 |
| Already tracked or by design | 1 |
| Refuted | 1 |

## What the measurements said

Function-level hygiene was already good, and the lint configuration is the
reason: of roughly 6,300 production functions only 60 exceeded 80 lines, and
exact copy-paste was rare. The debt was one level up, in what a type or a
file owns.

- Three files carried it: `main.rs` (25,485 lines, 224 commits since July,
  106 fix commits in its history), `ipc_server.rs` (21,787 lines, 123
  commits) and `protocol.rs` (5,256 lines). All three were still growing, and
  they changed together: `main.rs` with `ipc_server.rs` was the most frequent
  co-change pair in the repository.
- `TerminalView` had 117 fields and about 12,800 lines of `impl`. `Shared`,
  the state the IPC thread and the view exchange, had 43 fields, 29 of them
  `Arc<Mutex<_>>`.

## What changed, by theme

Finding ids are in backticks; the [register](findings/README.md) has the
evidence for each.

### 1. The upgrade path

The area with the most stability findings and the fewest tests that would
notice a break.

- **PTY readers are parked before the handoff snapshot** and resume if it
  fails (`handoff-readers-not-quiesced`,
  `server-lifecycle-handoff-quiesce-2`). A reader parks between escape
  sequences, not inside one, and settles terminal replies first.
- **The handoff wire is pinned by committed golden bytes** with a loss check
  that catches a renamed field (`handoff-golden-1`,
  `server-lifecycle-handoff-wire-closure-4`).
- **The sender's socket I/O is bounded and off the server's main select**; a
  late ACK can no longer leave two owners or none
  (`server-lifecycle-handoff-listener-1`, `handoff-blocking-io`).
- **An unparseable `config.toml` no longer aborts the upgrade**
  (`server-config-veto-1`); see decision 1.
- **The Debian watchdog no longer kills a successor that owns the sessions**
  (`postinst-upgrade-watchdog-2`). The server publishes `committing`,
  `committed` and `ready`; the installer signals a successor only after
  stopping it and re-reading that state.
- **One unrestorable session no longer discards the others**, a crash dump
  the new server cannot decode is kept, and an older client survives a frame
  it has no name for (`common-protocol-1`, `client-reader-fatal-decode-1`).

### 2. Blocking work on async workers, and writes nobody owned

- **Desktop PTY input goes through per-connection input lanes.** One program
  that stops reading stdin no longer freezes its window
  (`pty-write-no-owner`, `server-ipc-b-pty-input-1`).
- **Image decode is off the PTY reader and off the runtime workers**
  (`img-decode-gate-1`).
- **Settings server actions run on a worker thread**
  (`client-settings-ui-thread-blocking-2`).
- Beads `bd` calls, update verification and install, the `.git/HEAD` walk,
  `git` under the ref watcher and the crash-dump encode all moved off the
  paths they were blocking, each with a deadline.

### 3. Routing and authorization defaulted to "allow"

- **Every client frame is routed, guarded and admitted from exhaustive
  tables** with no wildcard arm (`remote-dispatch-denylist-3`,
  `server-ipc-b-dispatch-policy-2`, `server-ipc-a-message-policy-1`,
  `server-client-dispatch-route-2`). A new `ClientMessage` variant does not
  compile until it is classified for remote peers.
- **The client names the server frames it drops** instead of using a
  wildcard, and the frames that carry AI metadata for older peers are
  classified once (`ratchets-016-post-cutover-1`,
  `enum-evolution-fanout-1`).
- **"Connection C is attached to session S" is stored once**, on the
  session's own sink set (`server-ipc-a-attachment-triple-1`). Authority is
  checked again when a sink is installed and when it is admitted.
- **The keyboard owner and the pointer gesture owner are each decided in one
  place** on the client (`key-owner-router-1`, `grid-gesture-owner-1`).
- **A revoked remote device is refused at admission**, not only at the TLS
  handshake, and an unreadable trust store is never overwritten
  (`remote-revoke-admission-toctou-1`, `lan-trust-store-persistence-4`).

### 4. Replies matched by position or by string

- **Create answers are paired with their requests by launch id**
  (`client-ipc-create-correlation-1`, `create-correlation-fifo-1`).
- **A dialog keeps its reply with it**, so a second dialog cannot orphan a
  server-held prompt (`client-view-state-3`).
- **How a connection ended is a type**, on the desktop and the phone
  (`remote-link-outcome-1`, `client-ipc-connection-end-7`,
  `mobile-error-mapping-3`).
- **A Beads write timeout is a field, not wording**, and `bd` failures are
  classified from what it printed.

### 5. Twin implementations

- **Both tab strips paint through one skeleton** (`tab-strip-twin-1`,
  `chrome-tab-strip-dual-renderer-1`); tab-band screenshots are byte-identical
  before and after.
- **The two split trees share geometry and ratio rules**
  (`split-tree-twins-1`), after a fix that had reached only one copy left
  pane-divider drag resizing the wrong split.
- **The wire tree's leaf conventions are methods on the wire types**, used by
  client and server (`wire-tree-leaf-conventions-2`).
- **Every session re-home runs the same per-session commit**
  (`server-ipc-b-rehome-4`, `session-rehome-triplet-5`); one copy never
  revoked a phone's input lease.
- Both cold restarts, both LAN trust stores and both hook installers now go
  through one routine or are checked against each other.

### 6. State shared by convention

- **The focused session has one writer** (`client-view-state-2`). The view
  sets it; the reader thread can only post an intent. A final step keeps the
  keyboard and the focus ring on the same pane after every reconcile.
- **Pane-size announcements are decided in one place per thread**
  (`client-view-state-1`).
- **`LiveSession` is split** into shared handles and registry-locked metadata
  (`server-ipc-a-session-core-1`, `server-ipc-b-session-handles-3`), and
  output delivery has its own module with private fields.
- **The server has one owner for the config it is running on**; sessions no
  longer re-read the file when they start.
- A Beads workspace board is one struct with one reset, a window's Beads
  focus handles are one struct with one sync, and `PaneShell`'s three per-tab
  maps are one.

### 7. One thing declared in many places

- **Each fixed settings key is read and written through one table**; an
  unrouted key fails instead of reporting "Saved"
  (`client-settings-key-table-1`).
- **Each bindable action is one row** from which the bindings, the dispatch
  order and the settings page derive (`keybinding-action-table-1`). A
  snapshot test pins all 56 key names and defaults.
- **Each numeric range and each config default is stated once**
  (`common-protocol-3`, `client-settings-bounds-6`, `common-protocol-6`).
- **Test handshakes are built from one constructor**; `protocol.rs` is split
  into topic modules (`common-protocol-2`, `common-protocol-5`).

### 8. Gates that did not run, and dead weight

- **CI now checks** formatting, the lockfile, the lint guard's own tests, the
  installer scripts, fish integration, dependency bans, licences and sources,
  unused dependencies and secrets, with a weekly advisory run
  (`ci-gates-gap-4`, `pty-cli-hooks-script-gates-4`).
- **The 18 in-process probes and the golden wire fixture run under
  `cargo test`** (`test-harness-unrun-gates-1`).
- **The 016 launch-gate ratchets are retired** where the compiler now does
  their job (`ratchets-016-post-cutover-1`).
- **The GPUI fork is recorded as upstream plus one checked patch**
  (`gpui-fork-no-patch-artifact-5`).
- **Each E2E script declares its own rig**; 46 visual scripts share a helper
  library where their copies were identical.
- The dead second tab model, unused client API, a write-only status channel
  and stale manifest gates are gone, and `scribe-client` no longer links the
  whole server crate.

## Defects found beyond the audit

Independent review of the fixes found these. None was in the 160 findings.
All are fixed on this branch unless marked.

**Trust boundaries**

- **Any guest in a free-for-all share could approve a clipboard prompt.**
  Answers were matched by a guessable sequential id with no check of who
  sent them. A guest that can type could start a program that asks, approve
  the prompt and read the host's clipboard.
- **A guest removed from a share mid-attach kept receiving the session's
  output**, when its queued attach completed after a mode change, the owner
  leaving or the session moving to another window.
- **A phone's lapsed control lease could release a queued clipboard answer
  with content.**
- **A remote controller's "always allow" on a clipboard prompt became the
  session's policy**, so after the owner took the window back programs there
  read the host's clipboard unprompted. Separately, answering "always" in a
  remote window rewrote the answering machine's own clipboard policy in its
  `config.toml`.
- **The Debian installer, as root, followed symlinks in a user-owned
  directory** (truncating, chmod and chown of the target) **and signalled
  PIDs read from a user-writable file**; writing `-1` there made root kill
  every process. It also reinstalled a client binary from a user-writable
  path.

**Stability**

- **Keystrokes could go to a pane other than the one showing the focus
  ring**, in five situations found one after another: a project tab opened
  into an unfocused region; a process exit refocusing a tab with a focused
  split child; a replayed split tab; a split answered after the user had
  switched to another tab, where everything typed went to a shell in the
  hidden tab; and a cold restart, which brought every region back on its
  last tab instead of the tab that was active.
- **A selection or mouse drag released over the find box or a Beads control
  never ended.**
- **A local connection that died mid-request could deadlock its input
  lanes.**
- **A wedged old server held its successor for 300 seconds during a Debian
  upgrade**, freezing every terminal.
- **A terminal size query (`CSI 14 t`) was answered from the cell size at
  session creation.**
- **A settings window opened while the config could not be read could
  overwrite the user's Smart Selection rules** once the file was fixed.

**Tests that were not testing**

- `visual/paste-confirmation.sh` and `visual/config-reload.sh` typed or
  photographed before the pane was ready, and fail on the base about a third
  of the time under load.
- `func/viewport-debounce.sh` still expected the single resize a debounce
  gave; the server was changed to pacing on 21 December.
- One harness negative test passed vacuously because the daemon confirmed an
  attach by the last session it had seen.
- A link-opener unit test raced other tests' forks when running its script.

## Verification

- **Gates.** Every push followed a green run of the gate list above. At the
  final tip all ten pass: 2,497 tests passed, 0 failed and 4 ignored; clippy
  and the format check are clean; `lat check` reports 0 errors; the installer
  harness passes its 65 cases. The phone bridge passes its own 28 tests and
  the Flutter app its 72.
- **Independent reviews.** Twenty-two reviews by reviewers who had not seen
  the implementer's reasoning, covering every package that touched
  concurrency, a trust boundary, a wire format or shared view state. They
  rated 21 defects major and about 90 minor, and none a blocker. Every major
  one is fixed; the minor ones are fixed except the few listed under
  [what remains](#what-remains). The handoff, the server attachment model and
  the client input and focus work each went through two to four rounds.
- **End to end.** The E2E scripts were run natively (Xvfb, software Vulkan)
  against the base, at several points along the branch and at commit
  `9293c5ef`, three commits before the final tip; the three after it change
  clipboard decisions and were checked by the gates and by the remote-control,
  share-control and smoke scripts. At `9293c5ef`, of 137 scripts 120 pass and 17 fail. One of the 17 is a
  flake that passed 10 of 10 on rerun. The other 16 are listed
  [below](#e2e-scripts-that-fail-in-the-audit-harness); none of them is
  known to pass on the base. No script passes on the base and fails there, and `func/viewport-debounce.sh` went from failing to passing. The
  upgrade continuity script passed 30 of 30. Seven of the eleven PR-blocking
  scripts passed 3 of 3; the other four are among the 16.
- **Mutation checks.** Regression tests for bug fixes were run against the
  code without the fix and seen to fail; where that was not done the commit
  or its report says so.

Limits: reviewers read code and did not build it; platform behaviour on
Wayland, X11 and macOS was inferred from the vendored GPUI and platform
sources.

## What remains

**Structural, not attempted beyond a bounded step**

- `main.rs` and `ipc_server.rs` are still the two hotspots. The next cuts
  with the best ratio of value to risk, in order: move `reconcile_panes` and
  the CI strip sync out of `render()` (`render-pump-1`, bounded part done);
  move the restore machine's apply and verify methods off `TerminalView`
  (`client-view-state-6`); give the settings panels their own `impl` blocks
  (`client-settings-transient-state-3`); tighten the new
  `ipc_server/remote.rs` boundary by moving the tests that reach into it.
- `#[serde(other)]` for `AiProvider` and `AiState`, so a new value does not
  need a downgrade at all (`enum-evolution-fanout-1`): it changes wire policy
  and every exhaustive match.

**Known limits, documented where they live**

- Prompt marks still drift across a resize that re-wraps rows, after `clear`
  (ED 3), and when a reconnect snapshot carries rows the client never parsed.
- Past the alignment bound (4,096 bytes or 50 ms) a handoff can still split
  one escape sequence.
- `additive` is captured when an attach is authorized, so after a flip from
  single control to sharing a host's queued exclusive attach can clear a
  guest's sink that joined in between.
- The settings window cannot tell the server about a save when no terminal
  window is open: against an older server the only frame available would
  make the server close the settings window. It needs a small new request
  that an old server answers harmlessly.
- An older build uses a different restore-index lock file, so while old and
  new builds share a state directory two index writes can overlap; the lost
  entry is re-added at the next flush.

**Unrelated to the audit, noticed on the way**

- `scribe.fish` does not load on fish 3.3.1 (Ubuntu 22.04).
- The server gives a phone the reason "access revoked" for every way it ends
  a connection, including a disabled transport and a dormant LAN.
- A phone control operation that loses its link does not redial; the read
  loops do.

### E2E scripts that fail in the audit harness

Each fails at `9293c5ef` with the assertion shown. "Base" says how the
same script behaves on the base commit in the same harness. For none of them
is it established whether the cause is the harness or the product; the first
four are PR-blocking in the project's own CI, which was green on the base.

| Script | Assertion | Base |
|---|---|---|
| `visual/titlebar.sh` | region-titlebar tab title is not compact (87x31) | same |
| `visual/workspace-drag-tearout.sh` | dragging zero-tab empty chrome did not move the window | same |
| `visual/beads-board.sh` | could not measure A2 board top | same |
| `func/beads-board.sh` | real bd board never painted | same |
| `visual/clipboard-osc52.sh` | phase 3: releasing the selection did not copy it | same |
| `visual/tab-switching.sh` | phase 4: clicking the first titlebar tab never attached | same |
| `visual/mouse-reporting.sh` | expected one 30px jump control, found 0 | same |
| `visual/pane-grid-width.sh` | phase 2: a line of 116 characters painted 38 rows, the same as 115 | same |
| `visual/session-tooling.sh` | phase 4: the server sent no ScreenSnapshot for the session | same |
| `visual/window-chrome-bands.sh` | status bar at y=697 is not on screen | same |
| `func/pi-ai-lifecycle.sh` | expected signal 9 but child exited with code 137 | same |
| `visual/ai-indicator.sh` | provider hook did not paint the pane border | fails differently |
| `visual/settings-scrollbar.sh` | the overflowing page painted 0px of thumb | fails differently |
| `visual/terminal-images-visual.sh` | `chafa: command not found`, after its 14 render phases pass | fails differently |
| `visual/terminal-image-apps.sh` | `yazi: command not found` | not run |
| `terminal-image-release-gate.sh` | needs a candidate SHA; not a standalone script | not run |

## Findings register

[`findings/README.md`](findings/README.md) lists all 160 findings with the
verifier's verdict and what was done. Each scope file has the auditor's
evidence, the verifier's corrections and the proposed fix as written at the
time; line numbers there refer to the base commit.
