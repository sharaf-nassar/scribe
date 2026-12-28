# Maintainability and stability audit (December 2026)

A systematic audit of the whole repository for simplifications and refactors
that improve long-term maintainability and stability, followed by the fixes.
The audit produced 160 findings; 158 survived an independent attempt to refute
them, and this branch addresses all of them. Review of the fixes turned up
further defects that were not in the audit, including several on trust
boundaries; those are fixed here too and listed
[separately](#defects-found-beyond-the-audit).

- Base commit: `872925f5` (tag `v0.3.4`). Branch: `llm/great-fermi-akieic`,
  about 380 commits over the base, including three merges of `main` and this
  report. Pull request: #8.
- The report was first written at commit `0c9c063e`. Work done after the pull
  request opened is in [its own section](#after-the-pull-request-opened).
- Findings register: [`findings/`](findings/README.md), one file per audited
  scope, with a status for every finding.
- Two sections need the owner:
  [decisions this work could not make](#decisions-for-the-owner) and
  [what a person still has to check](#what-a-person-still-has-to-check).

## Outcome

| | At the base | On this branch |
|---|---|---|
| Automated tests (`#[test]` and friends) | 1,936 | about 2,780 |
| `cargo test --workspace` | 1 failure in this container | 2,751 passed, 0 failed |
| Installer regression cases | 24, run in no pipeline | 96, run in CI |
| `lat check` errors | 28 | 0 |
| CI Quality jobs | 4 | 8, plus a weekly advisory check |
| macOS clippy and unit-test job | cancelled at its time limit in every run seen on `main` | passes at `f28defea`; not run on anything later (see [verification](#verification)) |
| Lint suppressions on the allowlist | 12 | 11 |
| Output lost across a hot upgrade under load | 988 to 4,130 lines in 9 of 11 runs | contiguous in 30 of 30 runs at `9293c5ef` and 10 of 10 on the last build |

The last row is the headline. Sessions surviving an upgrade is the product's
defining promise, and at the base a pane that was printing during an upgrade
lost output almost every time. A new end-to-end test
(`tests/e2e/func/upgrade-output-continuity.sh`) measures it.

What did **not** improve much is the size of the two largest files:

| File | Production lines, base | Now | Inline test lines, base | Now |
|---|---|---|---|---|
| `crates/scribe-client/src/main.rs` | 21,735 | 23,507 | 3,749 | 8,744 |
| `crates/scribe-server/src/ipc_server.rs` | 15,645 | 14,567 | 6,141 | 7,416, plus 9,761 in `ipc_server/tests/` |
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

Decisions 22 to 28, made after the pull request opened, are listed
[further down](#decisions-made-after-the-pull-request-opened); most of them
concern remote desktops.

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
21. Settled 2026-12-26: commits need no `Signed-off-by` line. The rule is gone
    from `CONTRIBUTING.md`.

## What a person still has to check

The audit ran in a Linux container with no display server of its own, no
Docker daemon, no systemd session, no macOS and no Wayland compositor. A
native harness ran the E2E scripts under Xvfb with software Vulkan, which
covers a great deal, but not these:

**On macOS** (compiled, linted and unit-tested by the macOS CI job on the
pull request; nothing was run by hand)

- First launch of an updated packaged app runs both AI-hook setup scripts
  once and leaves `hook-setup-{claude,codex}.stamp`; the second launch runs
  neither.
- A session whose shell reports no directory now follows the shell's real
  working directory (the probe never worked on macOS before; see
  [below](#after-the-pull-request-opened)). Open a tab, `cd` in a shell
  without shell integration, and check the workspace name follows.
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

**Remote desktops and phones, on real machines**

- Everything about remote desktops in
  [the later section](#after-the-pull-request-opened) was exercised with a
  second desktop client on the same host (its own X display and home
  directory, through mutual TLS and the approval prompt), not on two
  machines, not over Tailscale and not with a real Pi. Copy from a program in
  a window the other machine has adopted; kill, quit and crash the owning
  machine's client and read what the remote shows.
- No phone was used. The fixes to a phone's terminal size after a desktop
  takes a session back were tested at the server only.

**In CI**

- Every job the pull request triggers passed at `f28defea`. At `f9df6e27` all
  passed but the macOS job, which GitHub cancelled after 15 minutes without a
  runner. [The last round](#the-last-round-before-merging) has not been through
  CI at all yet, so the macOS job is the first thing to look at after a push.
- The new weekly `advisories.yml` runs on a schedule and has not run yet.
- The nightly full E2E suite does not run on a pull request. Its scripts were
  run here in the project's Docker images (see [verification](#verification)).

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

## After the pull request opened

The pull request (#8) brought four things the first version of this report
did not have: a request from the owner for two remote-desktop fixes, the
project's own CI running on the branch for the first time, three merges of
`main`, and a correction to this report.

### Two remote-desktop fixes the owner asked for

**A program's copy reaches the machine being typed on.** With sharing on,
the owning machine's client adopts a window a remote desktop created, which
made the owning machine the window's controller, and OSC 52 copies (Pi's
included) landed on its clipboard instead of the remote's. Now a copy, a
paste request and the prompt for either go to the one desktop that last sent
the session a key, a paste or a mouse press, provided it is still in the
window's share, attached, admitted and able to handle clipboard frames;
failing that the typist before it, then the controller. A pointer merely
passing over a window is not typing. Phones never receive clipboard frames.

**Remotes are told what became of a window.**

| The owning machine | A window a remote started | Its own shared window |
|---|---|---|
| kills the window, closes its last session, or moves its last workspace away | The remote is told the window was closed there; Enter closes it | Same |
| quits | The remote is told the owner left; the sessions run on and Enter reopens the window | Same |
| crashes, is updated or drops | The share goes on: new roster and a notice, and the remote keeps output, input, control and copies | As for quitting |
| switches sharing off | The remote is told; the owning machine controls the window | Same |

Before, Kill Window sent remotes only the session exits, so their window
vanished without a word, and a returning owner was handed an empty extra
window instead of rejoining its own.

### Defects found on the way

- **Keystrokes typed around a tab switch could be dropped** (on `main` since
  October, default sharing mode). Every exclusive attach advanced the
  session's input generation, and keys stamped with the old one were
  discarded silently until the next inventory arrived: a short gap locally,
  the start of a command on a slow link. An attach now advances it only when
  it ends something: a phone's lease or request, another connection's sink,
  or an unowned session being adopted. Fenced input is now answered with the
  current inventory.
- **macOS never read a process's working directory** (since March). The
  probe passed the kernel a buffer 48 bytes smaller than the struct it asked
  for, so the call always failed and a shell that reports no directory kept
  its launch directory.
- **Opening a tab could close the region's Beads board**, its detail panel
  and Flow graph, when a frame was drawn before the new tab's directory
  arrived.
- **A phone's terminal size could come back after a desktop had taken the
  session over**, in three interleavings of release, resize and attach.
- **A remote's clipboard answer, parked behind a busy program, could still
  be written after its share ended.**
- **A displaced remote kept receiving tab-mirror frames** after a takeover,
  and a mirror of a tab moved to another window was never ended.
- **The owning machine could be locked out of its own window** by
  `participant_limit`, which counted it as a participant.
- **A macOS-only hang in one of this branch's own tests**: it wrote more to
  a PTY from the test's only thread than macOS buffers. The macOS job sat in
  it until its time limit.

### Decisions made after the pull request opened

22. **Clipboard requests follow the typist, not the controller.** This
    departs from spec 015 FR-013, which sent a shared window's requests to
    the owning machine.
23. **A program reads a remote device's clipboard only on that device's own
    word.** Its own "always allow" or "always deny" wins in both directions.
    Under a host policy of "allow", a guest typing in a window the owning
    machine is also in is asked once; a remote that has the window to itself
    is read under the host's policy, as before. Copies are never prompted
    beyond what the host's write policy says.
24. **A share a remote started outlives the owning machine's client**
    unless that machine quit, killed the window or switched sharing off. If
    the remote that started it drops while the owning machine has the window
    open, the window becomes the owning machine's.
25. **Remote peers cannot ask the server to run a resume command**
    (`CreateSession.resume_program`). `main` ran one if a trust rule named
    it; the server never tells a remote peer a resume command, so a remote
    client has none to send.
26. **The Program Resume policy is read from the applied config**, like
    every other server setting on this branch, not from the file at each
    spawn. A failed reload keeps the last applied policy.
27. **A shell that exits by itself in a window's last tab still closes the
    remote's window with no banner**, as a local window closes.
28. **A client built from `main` shows a "controlled by" banner when the
    owning machine kills its window**, where it used to close. Enter there
    claims a window that no longer exists and the client then closes; nothing
    is left behind on the host. Closing it at once would need a new frame.

Still open from this work: closing only the local view of an adopted window
needs a button the close dialog does not have; two rare last-session races
still show remotes only the session exits (a session being created at that
instant, a shell exiting by itself at that instant); and
`apply_session_resize` checks for a phone's size before it waits for the
terminal, so a phone that records its size in that wait can be resized over.

### The last round before merging

On 26 December the whole pull request was reviewed again at `f9df6e27`, and
what that review found was fixed, small items included. The fixes were
then reviewed three times by reviewers who had not written them. Each of those
reviews found more, much of it in the fixes themselves. Nearly every defect was
reproduced by a failing test before it was fixed. The changes made after the
third review, four small ones, were tested but not reviewed again.

- **A shell could be closed, or run unseen, when tabs and splits overlapped.**
  A split and a new tab answered within one frame ended with one shell in two
  tabs, and closing the old tab ended the new one's shell. A window whose last
  shell ended closed over a shell it had just asked for. The window used to
  pair new shells with panes by three different rules; now the reader records
  which request each shell answers, and the window goes by that alone.
- **An answer could reach a server that had not asked.** A choice on a
  clipboard, agent or device prompt, and clipboard contents already read, could
  go to the next connection, where a restarted server reuses its request ids.
- **A paste could end its own bracket.** Text containing the end marker ran
  the rest as typed input. Control characters in a bracketed paste now become
  spaces, as in xterm, on the server and in the client.
- **Upgrades.** Creates that raced a handoff were lost, a takeover nobody
  confirmed was reported as done, and unfinished image data could make the
  successor refuse the whole handoff.
- **Closing a tab never opened since the client started did nothing**, and
  windows were not told that such a tab's shell had ended.
- **The Codex hook installer** could move or drop a user's trust decisions. It
  now leaves user hooks where they are and publishes `config.toml` first.
- **Settings, Beads and phones.** Unedited fields were saved over newer values,
  queued Beads edits were lost without a word, and a phone that found its link
  dead while sending did not redial.
- **`visual/terminal-image-apps.sh` had never passed.** It read a debug log
  line with debug logging off. It now runs the pinned `yazi`, `chafa` and
  `gnuplot` to the end, locally and over SSH.

Decisions this round made:

29. **Tabs and splits are refused while an upgrade hands over**, with a
    message, instead of being started and lost.
30. **Switching saved environments off deletes all of them**, also those of
    windows with nothing running, as the feature's contract always said.
31. **Commits need no sign-off** (decision 21).

A further review of the whole pull request, at `f88d3c27`, found ten more
problems, most of them in that round's own code. All are fixed. Seven were
reproduced before they were fixed. Reviewers who had not written the fixes went
over those in the client three times and the others once. They found seven
defects in the client's, fixed but for one that needs an old server and a create
cut off half written. The last review found nothing above minor.

- **A server crash could close a window for good, and always lost its
  layout.** A window that had once outlived its last shell, because another
  was starting, kept a mark that it was empty, and closed when a crashed server
  came back with no sessions. Any other window stayed open, but deleted its
  saved layout half a second later, on `main` too. That layout is what brings
  the shells back, so it now goes only when those shells have ended or moved to
  another window.
- **Three more ways to lose track of a starting shell.** On a remote window or
  an older server, closing a refused split could end the next tab's shell, or
  leave a window open with nothing in it. Closing a restored tab's first pane
  before its shell started left the shell beside it in no tab.
- **The Codex installer switched a disabled Scribe hook back on** when Codex
  had recorded the choice without a hash.
- **A command for one image could be answered with another image's** placement
  number, or not at all.
- **Saved environments outlived being switched off** when the same edit broke
  the file and the server restarted on restricted settings.
- **Tabs left over from a restore without windows** could not be closed, and
  stayed in the strip after their shell had ended.
- **The phone dropped its delivery warning** for text confirmed just after its
  link closed, though the text was still there to send again.
- **A window taken back twice in a row** stayed lost the second time, or came
  back as a different window. This one is on `main` too.

Left as they are, on purpose: Kill Window does not end the shells of tabs left
over from such a restore, which are offered to the next window; a window whose
shells all end while its link is down keeps their layout, because that looks
like a crash; visible bytes of an image a handoff splits; a
guest displaced while it attaches still gets the screen it was being sent; a
full lane of about 1,000 quoted control keys can refuse an interrupt; and, on a
server that names no answers, a list that overtakes a split's answer leaves
its pane waiting until the next connection.

### The correction

The first version said four PR-blocking E2E scripts failed only in the audit
harness "while the project's own E2E run on the base was green". That was
wrong, and the pull request's first CI run showed it; see
[the E2E section](#e2e-scripts-that-were-red-before-the-audit).

## Verification

- **Gates.** Every push followed a green run of the gate list above. On the
  last build all of them pass: 2,751 tests passed, 0 failed and 7 ignored;
  clippy and the format check are clean; `lat check` reports 0 errors; the
  installer harness passes its 96 cases. The phone bridge passes its own 30
  tests and the Flutter app its 89. Before the final round the server's suite
  also passed 32 times while four copies of it ran at once.
- **The project's CI.** All checks passed at `f28defea`, among them the macOS
  clippy and unit-test job, which does not finish on `main`, and the
  PR-blocking E2E scripts in Docker. At `f9df6e27` only the macOS job did not
  pass; it was cancelled without a runner. The last round has not been pushed.
- **Independent reviews.** Twenty-six reviews up to `f28defea`, by reviewers
  who had not seen the implementer's reasoning, covering every package that
  touched concurrency, a trust boundary, a wire format or shared view state.
  Up to the pull request they rated 21 defects major and about 90 minor, and
  none a blocker; the four after it found one blocker, seven major and 21
  minor. Every major one is fixed; the minor ones are fixed except the few
  listed under [what remains](#what-remains). The last round is described in
  [its own section](#the-last-round-before-merging).
- **End to end.** At `1ec101d3` the scripts were run natively (Xvfb, software
  Vulkan): 138 of 142 passed, and that container could not run the other four.
  On the last build all of them were run in the project's Docker images:
  all 35 functional and all 84 visual ones pass, and the upgrade
  continuity script passed 3 more times, after 10 out of 10 the round before.
  Every script that was red on `main`
  [now passes](#e2e-scripts-that-were-red-before-the-audit).
- **Mutation checks.** Regression tests for bug fixes were run against the
  code without the fix and seen to fail; where that was not done the commit
  or its report says so.

Limits: most reviewers read code and did not build it; platform behaviour on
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
- The settings window cannot tell the server about a save when no terminal
  window is open: against an older server the only frame available would
  make the server close the settings window. It needs a small new request
  that an old server answers harmlessly.
- The client now takes the old restore-index lock as well as the advisory
  lock. Older builds can still expire a lease after 30 seconds. The new
  client checks that it still holds the lease before replacing the index.

The PR review also found two races across changes in ownership. A host
attach now decides whether to replace other viewers when it installs the
sink, after any replay waits. A close checks control and removes the
sessions in the same transaction, so a takeover cannot lose its sessions
to a close queued by the previous controller.

**Unrelated to the audit, noticed on the way**

- `scribe.fish` does not load on fish 3.3.1 (Ubuntu 22.04).
- Older servers give a phone the reason "access revoked" for every shutdown.
  New servers distinguish removal, disabled access and a dormant LAN. Only
  the last of those three permits automatic redial.

### E2E scripts that were red before the audit

Sixteen scripts failed in the audit harness at `9293c5ef`, and failed the
same way on the base commit. An earlier version of this report said the
project's own E2E run on the base was green and put the failures down to the
harness. That was wrong. The project's nightly run on `main` fails the same
assertions; it is marked informational, so it does not turn the run red, and
the PR-blocking smoke job does not run on `main` at all. The first pull
request for this branch was the first run to block on them.

Thirteen were then traced to their causes. Eleven were tests that had not
followed a product change and two were races in the test rig; one script
also uncovered a product bug. None was skipped or loosened; each fix was checked by breaking the
guarded behaviour and seeing the script fail.

| Script | Cause | Fix |
|---|---|---|
| `visual/titlebar.sh` (PR-blocking) | The workspace pill gained a frame (`3dc9cdca`), so the script measured the pill's label instead of the tab title. Titles are still 27x10. | `9a3c71ee` measures the open tab's title; limits unchanged |
| `visual/workspace-drag-tearout.sh` (PR-blocking) | The press landed after the 1.2 s window in which the region has no tab; a 6 px gap beside the pill had hidden that. | `db0a1215` holds the tab back and asserts none arrived during the gesture |
| `visual/beads-board.sh`, `func/beads-board.sh` (PR-blocking) | Both hovered a fixed point; the Beads mark moved 3 px. | `88eef550` finds the mark with the shared image oracle |
| `func/beads-board.sh` (now and then) | **Product bug.** Opening a tab could close the region's Beads board, detail panel and Flow graph: the new tab is shown before its directory is reported and was treated as another project. | `ca9d5b48`, with a unit test |
| `visual/tab-switching.sh` | The crop included the pane card's outline (`067e8ae9`), so the click hit the second tab. | `a1015c15` |
| `visual/clipboard-osc52.sh` | The drag started on card padding, not the grid; pastes are now `PasteInput` frames (`fe1d8559`). | `dedd9bab` |
| `visual/mouse-reporting.sh` | A tight crop for the jump control, a config rewrite that dropped the shared pane's sharing mode, and a stale scrollbar position. | `f4cb9173` |
| `visual/pane-grid-width.sh` | The card outline counted as ink on every row. Phase 1 also could not fail for the defect it guards (a client publishing two columns too many passed). | `35b30a19`; the mutant now fails |
| `visual/session-tooling.sh` | `RequestSnapshot` has been answered with a `SessionReplay` since `53ddcfbd`. | `3804a314`, with `scribe-test replay decode` and one client log line |
| `visual/settings-scrollbar.sh` | A new palette (`a3b6bff0`) put the thumb under a fixed brightness limit. | `7b5460a6` measures against the page's own ground |
| `visual/ai-indicator.sh` | The border moved to the card edge (`067e8ae9`); in CI the first check passed only because the baseline screenshot was blank. | `4f6ea0e3` |
| `visual/terminal-image-apps.sh` | The second client started while the first still held the singleton and exited at once. Behind that, the script read a debug log line with debug logging off. | `e3cdc533`, and the log level it needs in [the last round](#the-last-round-before-merging) |
| `func/pi-ai-lifecycle.sh` | An AI tab's process is now the shell, which exits 137 (`ed2cf71f`). | `ac64fb86` |

Still failing in the audit harness only:

- `visual/window-chrome-bands.sh`: all seven phases pass in the project's
  nightly run. Natively the 8 px status bar is in the capture but under the
  script's ink minimum, probably a font difference. The threshold was left
  alone.
- `visual/terminal-images-visual.sh` and `terminal-image-release-gate.sh`
  need tools or inputs the harness does not have (`chafa`; a candidate SHA).

## Findings register

[`findings/README.md`](findings/README.md) lists all 160 findings with the
verifier's verdict and what was done. Each scope file has the auditor's
evidence, the verifier's corrections and the proposed fix as written at the
time; line numbers there refer to the base commit.
