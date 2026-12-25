# Audit findings: build-tooling-packaging

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Root /home/user/scribe. Build entry is `justfile` (888 lines, 107 commits since July): ~25 lines of build/quality recipes, then ~750 lines of E2E recipes (62 hand-written `docker run` lines + a 75-entry script→recipe table). CI: `.github/workflows/quality.yml` (ratchets + clippy + test on Linux/macOS), `e2e.yml` (PR smoke of 11 scripts; nightly full suite is continue-on-error), `release.yml` (tag-only: deb/dmg/apk + minisign), `mobile.yml`, `native-macos-metal.yml`. Local-only gate: `.pre-commit-config.yaml` via unversioned `core.hooksPath=.beads/hooks`. Ratchets: three bash wrappers around text scanners — `tools/check-reachability.sh` and `tools/check-parity-inventory.sh` are Perl heredocs that regex-parse `scribe-client/src/main.rs`, `keybindings.rs`, `lib.rs`, `scribe-common/src/protocol.rs` and a 610-line markdown inventory; state lives in hand-edited `tools/reachability-baseline.txt` and the markdown itself. Packaging: cargo-deb metadata in `crates/scribe-server/Cargo.toml` (stable + dev variants, duplicated asset lists), `dist/debian/{preinst,postinst,prerm,postrm}` — postinst (1,244 lines, root) owns the live hot-upgrade state machine, client relaunch, two config/state migrations and AI-hook setup; `dist/macos/*` + `dist/ci/*` for DMG/notarize/version injection. Forks: `third_party/gpui-retained` (70,641-line copy of gpui+gpui_wgpu at zed f96212f2 selected by a `[patch]`), `unix-ancillary` (compile fix, `[patch.crates-io]`), two decoder crates (path deps). Toolchain 1.95.0 pinned in rust-toolchain.toml, workflows and Dockerfiles. `tools/release-me` is an unpopulated submodule; `release.sh` does not exist.

## ratchets-016-post-cutover-1: 016 launch-gate ratchets outlived the cutover: each protocol/module change hand-edits derived numbers, and the gate metric they protect is already wrong

- **Lane:** maintainability (Lens 1 change amplification + lens 9 expired scaffolding (hand-edited ratchet baselines; source parsed by regex))
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk low
- **Auditor scores:** Interest 4/5, Exposure 5/5, confidence 5/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `tools/check-reachability.sh:119-290 (perl strip_noise/fn_body/enum_variants; server-message and layout-action sections)`
- `tools/check-reachability.sh:317-347 (compare_count: any change to a -total count fails)`
- `tools/reachability-baseline.txt:26-35 (counts; comment says '80 and 73', values are 79/72)`
- `tools/check-parity-inventory.sh:284-423 (heading/footer/roll-up/prose number checks)`
- `tools/check-parity-inventory.sh:497-533 (source cross-check; only one direction for ServerMessage)`
- `specs/016-gpui-client-rebuild/parity-inventory.md:107,234,271 (rows marked unwired)`
- `specs/016-gpui-client-rebuild/launch-gate-checklist.md:218 (GO, scribe-38e.42 complete)`
- `crates/scribe-client/src/main.rs:19510-19518 (server_message_variant doc: 'compile-time half of the reachability gate')`
- `crates/scribe-client/src/main.rs:19965-20242 (dispatch_server_message; wildcard arm at 20239)`
- `crates/scribe-client/src/main.rs:6280,6862,20121,20202 (live senders/handlers the inventory calls unwired)`
- `.pre-commit-config.yaml:26-38 (hook path filters)`
- `.github/workflows/quality.yml:49-57`
- `justfile:30-41,65-72`

**Evidence**

The gate these scripts served passed on 2026-07-28 (launch-gate-checklist.md:218; commits 74e2864f, 1452e4c5) and the legacy client is gone, yet both checks still run in pre-commit, `just ready` and CI. Since 2026-08-01: reachability-baseline.txt 50 commits, parity-inventory.md 38 commits; 24 of 57 protocol.rs commits and 22 of 24 scribe-client lib.rs commits also had to touch the baseline. Of the baseline's 81 commits since July, 26 changed nothing but counts/comments; the last seven are pure count bumps (e.g. b3cff891: total 80→79, handled 73→72). Removing two protocol variants in b3cff891 required 11 hand-typed number edits in parity-inventory.md (2 headings, 2 footers, 2 roll-up rows, Total row, user-facing sentence, percentage basis, 'of those', in-client figure) plus 2 in the baseline. Goal state is reached for two of three metrics (I ran the script read-only: '79/79 modules wired, 72/79 server messages handled, 38/38 layout actions handled'). Meanwhile `tools/check-parity-inventory.sh --gate` prints NO-GO with 13 unreachable rows, of which at least these are wired in production: TransferWorkspace (main.rs:6862 → ipc_bridge.rs:1769), AgentPromptResponse (main.rs:6280), AgentActivity (main.rs:20202), WorkspaceTransferResult (main.rs:20121), BeadsIssueDetail/BeadsIssueWriteResult (arms in dispatch_server_message), ActionCompleted (ipc_bridge.rs:1244). The script header and the doc both claim 'Nothing here is hand-maintained'; the per-row reachable/unwired marker is hand-typed and nothing checks 'handled in source but marked unwired'. Path coupling has already drifted once: the parity hook's `files:` filter still names `(main|input)\.rs` while the script has read `keybindings.rs` since 3ca897f3, so a new `Bindings` field does not trigger the local hook.

**Why it matters**

(1) Every new ServerMessage/ClientMessage variant or `pub mod` costs 2-13 edits to numbers a machine re-derives and then compares against the typed copy; with parallel agent worktrees the single `counts` lines are a guaranteed merge-conflict point. (2) The scripts locate `fn dispatch_server_message`, `fn server_message_variant`, `fn handle_layout_action` by regex in main.rs, `pub struct Bindings`/`pub enum LayoutAction` in keybindings.rs and 4-space-indented variants in protocol.rs, so any split of the 25k-line main.rs (the audit's top hotspot) or reformat of the enums breaks pre-commit and CI with 'could not find fn …'. (3) 'Handled' means 'variant name appears textually in the body of dispatch_server_message': a variant routed to one of the 10 sub-dispatchers that each end in their own `other => unhandled_server_message` arm (main.rs:20761…21508) still counts as handled. (4) A gate that reports NO-GO for wired features teaches people to ignore it.

**What the auditor ruled out**

Read lat.md/architecture.md 'Parity Inventory Gate', 'Requirement Derivation', 'Go Threshold' and the reachability section: intent is explicitly pre-cutover ('Cutover requires every user-facing row to be reachable'; '--gate … is meant to fail until the wiring beads it measures have landed'). No document assigns the inventory a post-cutover role. docs/solutions/conventions/settings-controls-need-runtime-consumers.md shows the 'implemented but unwired' class is real, so the module import-closure check keeps value; that is why the proposal keeps it. Checked specs/017 spec: not dispositioned there. Not tracked in .beads/interactions.jsonl beyond the original gate bead.

**Proposed change**

Step 1 (compile-time replaces Perl): in `dispatch_server_message` replace the `other =>` wildcard (main.rs:20239) with an explicit or-pattern of the seven deliberately unhandled variants (`AgentRequestAccepted | AgentResponse | EnvPreflightResult | ReleaseList | TrustedDeviceList | TrustedNetworkList | UpdateCheckResult`) bound as `other @ (...)`, with the existing 'settings-window / CLI-only' rationale as its comment. rustc then forces a decision for every new variant, independent of which file the function lives in. Step 2: delete the server-message and layout-action sections and all `counts` lines from check-reachability.sh / reachability-baseline.txt; keep only the unwired-module import closure (baseline is empty today, so it becomes 'fail on any unwired `pub mod`', and the script prints the counts instead of comparing them). Step 3: freeze parity-inventory.md as the historical record of the 016 gate (one header line stating GO 2026-07-28 and that it is no longer maintained), then remove tools/check-parity-inventory.sh, the `parity-inventory`/`parity-gate` recipes and `just ready` line (justfile:35-41,68), the pre-commit hook (.pre-commit-config.yaml:33-38) and the CI step (quality.yml:54-57); update lat.md/architecture.md and CLAUDE.md. Step 4: fix the reachability hook to pass `--working-tree` semantics unchanged. Other auditors' main.rs splits then need no ratchet migration plan beyond keeping `mod` declarations.

**Pinned by**

Product behaviour: the or-pattern is semantically identical to the wildcard today; pinned by the existing `dispatch_server_message_*` tests in crates/scribe-client/src/main.rs (22083, 22214, 22221) and by rustc exhaustiveness. Tooling: run `tools/check-reachability.sh --working-tree` before/after and confirm the module line is unchanged (79/79).

**Enables / depends on**

Unblocks any split of scribe-client/src/main.rs and reformatting of protocol.rs enums; removes two of the three source-parsing ratchets.

**Reviewer: what was re-checked**

Re-read both scripts, the baseline, the inventory, the dispatcher and lat.md. (1) tools/reachability-baseline.txt:26-35 holds six hand-typed `counts` lines; the comment at :28 says '80 and 73' while the values are 79/72 (stale after b3cff891, whose baseline diff is exactly 80->79 / 73->72). tools/check-reachability.sh:317-347 `compare_count` fails on ANY inequality, including the neutral `-total` keys. (2) Churn reproduced: baseline 81 commits total (churn.txt rank 3), 50 since 2026-08-01; parity-inventory.md 38; 24 of 57 protocol.rs commits and 22 of 24 scribe-client lib.rs commits co-touch the baseline. b3cff891 changed 26 lines of parity-inventory.md plus 4 of the baseline. (3) The inventory is wrong about production: its 13 em-dash rows (parity-inventory.md:107,130,131,132,160,161,228,230,231,234,269,270,271) include variants with live senders/handlers: ipc_bridge.rs:1769 TransferWorkspace, :2011 AgentPromptResponse, :1244 ActionCompleted, :1654 RequestBeadsIssueDetail, :1677 BeadsIssueWrite; main.rs dispatch_server_message arms for AgentActivity, BeadsIssueDetail, BeadsIssueWriteResult, WorkspaceTransferResult, and RunActionCorrelated (main.rs:20218 -> 21166). The other three (AgentRequest, AgentRequestAccepted, AgentResponse) are scribe-cli frames (crates/scribe-cli/src/main.rs:553). check-parity-inventory.sh:520-533 skips every row whose variant IS handled (`next if $handled{...}`), so nothing checks 'handled in source but marked unwired'; the script header's 'Nothing here is hand-maintained' is false for the marker cells. (4) Gate passed: launch-gate-checklist.md:218 'GO. scribe-38e.42 is complete'. lat.md/architecture.md:365-389 describes the inventory purely as the 016 cutover metric and is itself stale (says 203 rows and `input.rs`; the script reads keybindings.rs at :503). (5) .pre-commit-config.yaml:37 still filters on `(main|input)\.rs` while the script reads keybindings.rs. (6) Regex coupling confirmed: fn_body/enum_variants (check-reachability.sh:146-176) die with 'could not find fn ...' if dispatch_server_message, server_message_variant or handle_layout_action leave main.rs, and enum_variants depends on 4-space indentation. (7) 'Handled' = textual mention inside dispatch_server_message (:262-263); 13 further `unhandled_server_message` sites exist in sub-dispatchers (main.rs:20664-21508). handle_layout_action (main.rs:4283) has no wildcard arm, so rustc already enforces what the layout-action section re-derives. Not dispositioned in specs/017 or specs/022; .beads/interactions.jsonl only records the original gate beads (scribe-38e.93/.94/.95). I did not execute the scripts; the 72/79, 79/79, 38/38 and '13 unreachable' figures are consistent with the baseline and my row count of the document.

**Reviewer: corrections**

More rows are stale than the auditor listed: RequestBeadsIssueDetail, BeadsIssueWrite and RunActionCorrelated are also wired, so at least 10 of the 13 'unwired' rows are live in the GUI client and the remaining 3 are CLI-only by design. parity-inventory.md:176 prose still says the reader handles '77 variants' (actual 72), which the script does not check. lat.md/architecture.md Parity Inventory Gate section is stale too (203 rows, input.rs). `3ca897f3` is the cutover-packaging commit; it is the last commit to touch check-parity-inventory.sh.

**Reviewer: assessment of the proposal**

Sound. Step 1 works: ServerMessage (protocol.rs:1422) is not #[non_exhaustive], dispatch_server_message's only catch-all is `other =>` at main.rs:20239, and the seven baseline names are exactly the unnamed variants, so `other @ (A{..}|B{..}|...)` is semantically identical and makes rustc the gate regardless of which file the function lives in. It does not close the sub-dispatcher gap (their `other =>` arms stay), which is the same hole the Perl check has today. Step 2 is safe: the layout-action section is already redundant with rustc. Step 3 hidden couplings to handle: `lat check` (architecture.md 338-389 and test.md ~5349-5402 reference the gate and scribe-38e.42 metric), CLAUDE.md/AGENTS.md ratchet list, quality.yml:54-57, justfile:35-41 and :68, and the spec-016 requirement-register coverage check dies with the script (acceptable: it only guards a finished spec). What is lost: the only place a new ClientMessage variant must be recorded, but that record is already unenforced and wrong. Do step 1 first and alone; it is the part that unblocks main.rs splits.

## postinst-upgrade-watchdog-2: Debian hot-upgrade watchdog treats 'readiness log line not seen in 30 s' as failure and kills the successor that already owns every PTY

- **Lane:** stability (Lens 4 lifecycle / lens 3 invariant in a log string (shell-to-Rust contract))
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Severity 5/5, Likelihood 2/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `dist/debian/postinst:824-885 (spawn_upgrade_server; grep 'IPC server listening' at 875; returns 1 on watchdog expiry at 884)`
- dist/debian/postinst:992-1078 (UPGRADE_OK branch; `kill "$UPGRADE_PID"` at 1025; ORIGINAL_SERVER_ALIVE prompt logic 1026-1057)
- `dist/debian/postinst:712-740 (cold_restart_server)`
- `crates/scribe-server/src/main.rs:103-110 (EnvFilter from RUST_LOG; comment that postinst greps stdout)`
- `crates/scribe-server/src/main.rs:299-372 (run_upgrade_receiver: receive_handoff, handoff_committed, restore, then run_server_loop)`
- `crates/scribe-server/src/main.rs:551-585 (info!("IPC server listening") immediately before the select that first installs the SIGTERM handler)`
- `crates/scribe-server/src/main.rs:263-290 (macOS path distinguishes !handoff_committed)`
- `crates/scribe-server/src/handoff.rs:883-912 (socket claimed, then ACK; 'the ACK is what tells the old server to exit')`
- `tests/install/postinst-regressions.sh:18-27,201-222 (harness sources functions only; fake server echoes the literal itself)`

**Evidence**

Sequence today: successor claims the socket and sends ACK (handoff.rs:903-906) → predecessor exits → successor rebuilds every session (`SessionManager::restore_from_handoff`, `activate_pending_sessions`) → only then logs `IPC server listening` (main.rs:551). postinst polls the log once a second for HOT_RELOAD_READY_TIMEOUT_SECS=30 (postinst:35,872-882); on expiry it runs `kill "$UPGRADE_PID"` (1025). Between ACK and main.rs:551 no SIGTERM handler exists yet (it is created inside the select at ~580), so the kill is the default disposition: the process dies, all PTY masters close, every shell gets SIGHUP, no final dump is written (the predecessor deliberately wrote none). Because the predecessor has already exited, ORIGINAL_SERVER_ALIVE=0, so the script skips the 'Save your work, press Enter' prompt (1052) and the deferred-restart flag path (1041) and cold-restarts immediately. The code's own comments say restoration time scales with load: postinst:870-871 ('Large live scrollback snapshots can make handoff restoration take much longer than 5 seconds, so use a longer watchdog') and handoff.rs:885-889 ('proportional to session count … a large enough session set made that race a guaranteed loss'). The previous response to this class was to raise the timeout (5cb21fc7), not to stop killing. The Rust side already models the distinction (`handoff_committed`, main.rs:263-290) but only the launchd path uses it. The readiness signal is an `info!` line filtered by RUST_LOG (main.rs:103) and its text is pinned only by a comment and lat.md/server.md:904; the only test stubs the server with `echo "IPC server listening"`, and no E2E runs the real postinst (grep of tests/e2e and docker).

**Why it matters**

Trigger path A: restore + activation exceeds 30 s (many sessions, large replay snapshots, a host busy unpacking other packages during `apt upgrade`). Trigger path B: the info line is not emitted or not matched (RUST_LOG above info reaching the successor on the non-sudo branch at postinst:863, or anyone rewording the message in Rust). In both, a handoff that had already succeeded is converted into loss of every running session, silently, during an upgrade advertised as zero-downtime, including through the in-app updater which runs this same postinst.

**What the auditor ruled out**

Read lat.md/server.md:39, 904 and the 'Binary Change Detection' paragraph (1024): they document the log line as the readiness channel and the 30 s bound, and say nothing about the post-ACK timeout case. Checked that UPGRADE_PID is the server itself, not a wrapper (postinst:858-865: `"$1" --upgrade … & echo $!`). Checked sudo path: env_reset makes trigger B unlikely under sudo/pkexec, so likelihood rests mainly on trigger A. Checked the crash-recovery dump: at best it restores scrollback content from a dump up to 30 s older than the handoff; processes are gone. Checked specs/017-audit-findings-triage/spec.md and .beads/interactions.jsonl for watchdog/UPGRADE_PID/HOT_RELOAD: not tracked.

**Proposed change**

Give the shell a typed, level-independent signal and a third outcome. (1) Rust: in `updater::post_upgrade` add `write_upgrade_status(phase)` that atomically writes `<runtime_dir>/upgrade-status` containing `committed <pid>` right where `*handoff_committed = true` is set (main.rs:317) and `ready <pid>` where the readiness line is logged (main.rs:551, upgrade mode only); keep the log line. (2) postinst: `spawn_upgrade_server` returns 0 = ready, 2 = committed but not ready at the deadline and UPGRADE_PID alive, 1 = never committed or process died. Only 1 enters the existing kill + cold-restart branch. For 2: never signal UPGRADE_PID, record the runtime generation, print that the server is still restoring, and skip the client relaunch (or keep polling with a much larger bound). (3) Move postinst:955-1079 into a function `upgrade_running_server` defined above the `SERVER_RUNTIME_GENERATION=` line so the harness can source it. Interim one-liner if (1) is deferred: before line 1025, skip the kill when the upgrade log contains 'handoff received'.

**Pinned by**

New case in tests/install/postinst-regressions.sh: a fake successor that writes `committed`, never writes `ready`, with HOT_RELOAD_READY_TIMEOUT_SECS=2 and `cold_restart_server` stubbed to record calls; assert the fake PID is still alive and the stub was not called. Plus a Rust unit test for `write_upgrade_status` and an assertion in tests/e2e/func/hot-reload.sh that the status file reads `ready` after a real `--upgrade`, which pins the cross-language contract that the echo stub cannot.

**Enables / depends on**

Makes the postinst main flow testable (see postinst-duplicates-rust-6); lets `just test-install` become a meaningful CI job (ci-gates-gap-4).

**Reviewer: what was re-checked**

Read dist/debian/postinst:824-885 and 955-1079, crates/scribe-server/src/main.rs:103-372 and 397-600, handoff.rs:840-915. Sequence holds: receive_handoff claims the socket (handoff.rs:903), sends ACK (:906), then run_upgrade_receiver does restore_from_handoff (a sequential per-session loop, session_manager.rs:681-708 calling apply_handoff_content), run_server_loop does activate_pending_sessions, and only then `info!("IPC server listening")` (main.rs:551). The SIGTERM handler is first created when `wait_for_sigterm()` is polled inside the select (main.rs:579, :647-650), so before that the default disposition applies. postinst polls for the literal for HOT_RELOAD_READY_TIMEOUT_SECS=30 (:35, :872-882) and on expiry runs `kill "$UPGRADE_PID"` (:1025) then, because the predecessor already exited on ACK, ORIGINAL_SERVER_ALIVE=0 so both the deferred-restart branch (:1041) and the /dev/tty prompt (:1052) are skipped and cold_restart_server (:712-740, pkill -f by path) runs. The predecessor writes no final dump on handoff (main.rs:590-598 comment). The in-app updater runs this same script via `pkexec dpkg -i` (updater.rs:686-705). The harness strips everything from the SERVER_RUNTIME_GENERATION line on (postinst-regressions.sh:23-27) and its fake server echoes the literal (:211-212). New supporting evidence: 5cb21fc7 (2026-04-18) said 'Large sessions could blow past the Debian postinst watchdog' and fixed it by emitting the line 'immediately after socket bind so upgrades are not gated on restore work'; 9ecd0a8d (2026-08-10) moved the line back behind restoration and activation (main.rs:546-549 comment), so the watchdog is gated on restore work again while the kill-on-expiry branch was never revisited. lat.md/server.md:904-910 documents the readiness line and predecessor retirement but nothing about expiry after ACK. specs/022-debt-paydown/spec.md:88 lists 'changing the postinst readiness protocol' as a non-goal of that run only, which is a scope exclusion and not a disposition.

**Reviewer: corrections**

The Rust-side commit point is later than the real one: `*handoff_committed = true` (main.rs:317) is set only after receive_handoff returns, and receive_handoff performs a blocking `flock(LOCK_EX)` (handoff.rs:912 -> ipc_server.rs:4607-4609) AFTER the ACK. So there is a third trigger the auditor missed: a predecessor that is slow to release the singleton lock stalls the successor after it already owns every PTY fd and before either marker. The successor's PTY ownership begins at send_ack (handoff.rs:906), not at main.rs:317.

**Reviewer: assessment of the proposal**

Direction is right and has a precedent: macOS already uses a typed readiness marker (`macos_launchd::record_active_slot`, main.rs:537-544) instead of a log grep. Required amendment: write the `committed` status at send_ack inside receive_handoff, not where handoff_committed is set, or the blocking flock window reproduces the kill. The exit-2 path must bypass cold_restart_server as well as the kill (the proposal does), and must also skip `run_user_systemctl stop` side effects that assume readiness. spawn_upgrade_server and the configure body are not in compute_server_runtime_generation's hashed set (postinst:311-337), so the edit does not force a reload by itself. Smaller interim with most of the payoff, postinst-only: in the failure branch, if UPGRADE_PID is alive and upgrade.log contains 'received PTY fds' / 'handoff received', do not kill and do not cold-restart; print that restoration is still in progress. Validation cannot use a live `--upgrade` without approval (constitution); the harness case with a fake successor plus a Rust unit test is the right pin, but the harness only becomes able to drive the branch once the configure body is wrapped in a sourceable function.

## e2e-rig-in-justfile-3: Each E2E script's rig (timeout, shared pane, wire tap, seeded config) is declared in a bespoke justfile recipe plus a mapping table instead of with the script

- **Lane:** maintainability (Lens 1 duplicated source of truth (justfile vs test scripts vs entrypoint); lens 8 test-suite drag)
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 5/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `justfile:143-153 (shared flag variables)`
- `justfile:226-252 and 301-331 (generic e2e-func / e2e-visual, hardened flag block duplicated verbatim)`
- justfile:358-751 (62 dedicated `docker run --rm --network none …` recipes)
- justfile:754-769 (`e2e` case table of per-script env)
- justfile:773-888 (`e2e-all-visual`: 75-entry mappings array + inventory diff)
- docker/entrypoint-visual.sh:8-12 and docker/entrypoint-func.sh:55-59 (existing `# e2e-timeout:` header)
- `tests/e2e/func/ai-launch-smoke.sh:3 (header 120) vs justfile:259-260 (TEST_TIMEOUT=180)`

**Evidence**

justfile is the fourth most-churned file in the repo since July (107 commits, 27 of them fix commits), almost all of it the E2E section. Exhaustive counts: 62 raw `docker run` recipe lines, 63 `e2e-visual-*` recipes, 56 `-e TEST_TIMEOUT`, 29 `-e SCRIBE_SHARE_TAP`, 21 `-e SCRIBE_SHARED_PANE`, 18 `-e SCRIBE_EXTRA_CONFIG="$(cat …)"`. Adding one visual test touches three places (script, recipe, mappings entry). Past failures of exactly this shape: 511889d3 ('just e2e-all-visual aborted with exit 2 before starting any suite because its mappings array had drifted', six scripts missing); 61ebb255 (adding the stale-image guard meant a 133-line edit across the recipes); 62ad5940 (nightly repaired by adding one script's env to the `e2e` case table). The project already started moving the declaration into the script: the entrypoints read `# e2e-timeout:` 'so `just e2e-visual <script>` runs it correctly without a bespoke recipe per script', and 25 scripts carry the header, but 14 of those also have the number repeated in a recipe, and one already disagrees (func/ai-launch-smoke.sh: 120 in the header, 180 in its recipe; `just e2e` at justfile:767 runs it through the generic path, so the same test has two budgets depending on entry point). Dedicated recipes also silently lack what the generic runner has: no `image=` (only tab-mirror grew one), no hardened profile, no RUST_LOG pass-through.

**Why it matters**

Running a script through the wrong entry point (`just e2e-visual visual/tab-switching.sh`) starts it without its shared pane, tap or seeded config and it fails for reasons unrelated to the product; any cross-cutting change to how containers are launched (new mount, new guard, new profile) is a 60-line edit; the aggregate can only stay correct through a hand-kept table that has already broken the nightly once.

**What the auditor ruled out**

Read the recipe comments: they carry real rationale (why a test needs the tap, why animations are unpinned), which should move with the declaration, not be lost. Checked that SCRIBE_EXTRA_CONFIG is multi-line TOML consumed at docker/entrypoint-visual.sh:439-440, so `--env-file` alone cannot replace the recipes; the runner must read the file on the host. Checked variants that run one script under two environments (hidpi pairs at justfile:500-501 and 647-648, update trigger/dismiss, github fixture): these legitimately stay as thin recipes. lat.md/test.md documents the recipes by name, so names should survive as aliases.

**Proposed change**

Extend the existing header convention and add one host-side runner. New headers parsed from the script: `# e2e-env: KEY=VALUE` (repeatable: SCRIBE_SHARED_PANE=1, SCRIBE_SHARE_TAP=1, SCRIBE_KEYRING=1, …), `# e2e-config: <file under tests/e2e/visual>` (becomes SCRIBE_EXTRA_CONFIG), `# e2e-docker: <flag>` (the one `--cap-add NET_ADMIN`), `# e2e-mount: <host>:<container>:ro` (the two contract/mock mounts). New `tools/e2e-run.sh <func|visual> <script> [image] [profile]` builds the single `docker run` (image-current check, hardened flags, gpu flags, e2e_output, pass-through of TEST_TIMEOUT/RUST_LOG and any caller-set e2e-env key so hidpi variants keep working), with `--print` to emit the argv. `e2e-func`/`e2e-visual` call it; the 60 dedicated recipes shrink to one-line aliases (`e2e-visual-find: (e2e-visual "visual/find-overlay.sh")`) or are deleted; `e2e-all-visual` and `e2e` iterate the directory inventory directly, deleting the mappings array, its diff check and the case table. Move each recipe's explanatory comment to the top of its script. Order: runner + headers first with recipes still in place, compare argv, then collapse.

**Pinned by**

Characterization before collapsing: for every script, diff `tools/e2e-run.sh --print` against `just --dry-run <its current recipe>` (a throwaway loop over the 75 mappings). Then one `just e2e-all-visual` run comparing test-output/e2e-visual-summary.jsonl (same 75 scripts, same statuses) and the PR smoke job in .github/workflows/e2e.yml.

**Enables / depends on**

Makes the nightly aggregate self-maintaining; a prerequisite for sharding the visual suite in CI.

**Reviewer: what was re-checked**

Read justfile:140-153, 220-345, 345-751 and 754-888, docker/entrypoint-visual.sh:1-30 and :432-445, entrypoint-func.sh:55-62, tests/e2e/func/ai-launch-smoke.sh:1-6, .github/workflows/e2e.yml. Counts reproduced: 62 `docker run --rm --network none` lines, 63 `e2e-visual-*` recipes, 56 `-e TEST_TIMEOUT`, 29 SCRIBE_SHARE_TAP, 21 SCRIBE_SHARED_PANE, 18 SCRIBE_EXTRA_CONFIG. Filtering the dedicated section for lines that are not the uniform `docker run ... -e K=V ... scribe-test-visual /tests/<script>` shape leaves only about eight real exceptions (cap-add NET_ADMIN for settings-trust, two extra -v mounts for beads recipes, the image parameter on tab-mirror, two hidpi variants, the update pair loop, the terminal-images RUST_LOG wrapper), so the recipes really are one template with per-script env. The hardened flag block is duplicated verbatim at 232-246 and 311-325. The mapping table plus inventory diff (773-866) and the `e2e` case table (758-769) are hand-kept; 511889d3 is a six-line fix restoring drifted mappings, 61ebb255 is a 133-line justfile edit for one cross-cutting guard, 62ad5940 adds one case-table line to repair the nightly. The header convention exists (entrypoint-visual.sh:8-12 says it is there so a script 'runs correctly without a bespoke recipe per script'). ai-launch-smoke.sh:3 declares 120 while justfile:259-260 sets 180 and `just e2e` reaches it through the generic path, so the budget depends on the entry point. justfile has 107 commits since July. Not tracked in specs/017 or specs/022 (022 only adds one recipe plus map entry).

**Reviewer: corrections**

The mappings array has 74 entries, matching 74 executable visual scripts (not 75). 26 scripts carry `# e2e-timeout:` (not 25). Fix-commit count for justfile is 29 by subject match (auditor said 27). The claim that 'the runner must read the [config] file on the host' is wrong: every *-config.toml lives under tests/e2e/visual/, which is bind-mounted at /tests:ro, so the in-container entrypoint can read it.

**Reviewer: assessment of the proposal**

Would work, but a smaller change gets most of it: teach the two entrypoints, which already parse `# e2e-timeout:`, to also parse `# e2e-env: K=V` and `# e2e-config: <file>` from the script and export them before anything else. No new host tool is needed for the roughly 55 env-only recipes; only docker-level differences (NET_ADMIN, two extra mounts, alternate image) stay as thin recipes. Constraints the change must respect: entrypoint-visual.sh reads SCRIBE_VISUAL_APP at line 7 and re-execs under dbus-run-session at 18-27 based on SCRIBE_KEYRING/NOTIFY/IME/FILE_CHOOSER, so header parsing has to run before both; 'explicit caller env wins' must hold so the hidpi variants (RESOLUTION, GPUI_X11_SCALE_FACTOR) and e2e-visual-update keep working; SCRIBE_SHARED_PANE appends to the config after SCRIBE_EXTRA_CONFIG (:439-444) and that order must be kept. PR CI calls named recipes (e2e.yml:116-130) and lat.md/test.md names recipes about 55 times, so keep the names as one-line aliases. Dedicated recipes use `e2e-visual-image-current` while generic ones call `just e2e-image-current "$image"`; unify on the latter. Validation needs Docker runs, so it cannot be compiler-verified.

## ci-gates-gap-4: Half the documented gates run only in an opt-in local hook; CI does not check formatting, cargo-deny, machete, secrets, the lockfile, or the root-run maintainer scripts

- **Lane:** maintainability (Gates documented but not enforced in CI)
- **Reviewer verdict:** Confirmed; value 4/5; effort S; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 5/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- .github/workflows/quality.yml:63-113 (rust job: toolchain components `clippy` only at 83; steps are `just clippy` and `just test`)
- `.pre-commit-config.yaml:5-16,47-80 (gitleaks, taplo, cargo fmt --check, clippy, test, deny, machete)`
- `.beads/hooks/pre-commit:5,46-52 (hard-coded INSTALL_PYTHON path; exits 1 if pre-commit absent)`
- CONTRIBUTING.md:41 ('`just ready` runs the checks CI runs: formatting, lints and tests')
- `justfile:26-28,109-115 (lint-suppressions-tests, test-install, test-install-vulkan-guard: referenced by no workflow or hook)`
- `deny.toml:33-91 (advisory ignores with review-by dates)`
- .github/workflows/e2e.yml:142-148 (nightly `continue-on-error: true`)
- `.github/workflows/release.yml:66-74 (the only place a .deb is ever built)`

**Evidence**

Exhaustive grep of .github/ for fmt, deny, machete, gitleaks, taplo, test-install, postinst-regressions, lint-suppressions-tests returns nothing. The hooks are activated by `core.hooksPath=.beads/hooks`, a local git config value that a fresh clone does not have, and the hook file embeds one developer's pipx path. The repo now merges GitHub PRs (#4 c89c62d1, #5 4b3629f4) and has a CONTRIBUTING.md whose one sentence about CI is false for formatting. Drift where nothing enforces: 9 of the 14 advisory ignores in deny.toml are past their own 'Review by' date as of 2026-12-23 (2026-08-01 ×2 blocks, 2026-09-01, 2026-10-01 ×3 blocks; lines 37, 40, 48, 51, 57, 63), including two unsoundness advisories (anyhow RUSTSEC-2026-0190, rand RUSTSEC-2026-0097). tests/install/postinst-regressions.sh (643 lines, the only tests for 1,244 lines of root-run shell that performs the live upgrade) runs in neither CI nor pre-commit; postinst has 4 fix commits since July. The Debian package is first assembled on a release tag. CI cargo invocations do not pass `--locked`, so a Cargo.toml change with a stale Cargo.lock passes. Formatting itself is currently clean (I ran `rustfmt --check` over all crate roots read-only: no diffs), so this is a missing guard, not existing damage.

**Why it matters**

Any contributor or agent session without the hook chain (fresh clone, cloud container, `--no-verify`) can land unformatted code, a new unlicensed/unknown-source dependency, an unused dependency, a committed secret, or a postinst regression, and nothing fails until a maintainer's local commit or a user's upgrade. The local hook compensates by running clippy plus the full workspace test suite on every Rust commit, which is the slowest possible place for them.

**What the auditor ruled out**

CLAUDE.md/AGENTS.md state the gap openly ('pre-commit … broader than CI'), so it is known, but no spec, lat.md section or solutions entry gives a reason for it; lat.md/test.md describes `just test-install` as a regression suite without saying where it runs. The E2E images run `--network none`, which explains why cargo-deny (needs the advisory DB) is not in E2E, but not why it is absent from quality.yml. Checked specs/017 spec: not dispositioned.

**Proposed change**

In quality.yml add one cheap `hygiene` job on ubuntu (no Rust build needed for most of it): `cargo fmt --all -- --check` (add `rustfmt` to components), `cargo deny check` and `cargo machete` installed through the existing checksum-verified dist/ci/install-tool.sh, gitleaks action, `bash tests/install/postinst-regressions.sh`, `tools/check-no-new-lint-suppressions-tests.sh`. Add `--locked` to the `clippy` and `test` recipes' CI invocations (env `CARGO_LOCKED`-style flag or separate `just ci-clippy`). Add a deny.toml date check: a 10-line script that fails when a 'Review by YYYY-MM-DD' comment is in the past, so expired exceptions surface as a red job instead of a comment. Fix CONTRIBUTING.md:41. Optionally then drop `cargo-test`/`cargo-clippy` from the per-commit hook in favour of `just ready` before push. Longer term, a weekly job that builds the .deb with `cargo deb` and runs tests/install/dev-package-smoke.sh --package-only so packaging breaks are found before a tag.

**Pinned by**

The gates are the tests. Expect the first run of the date check and possibly `cargo deny check` to fail on the nine expired ignores; triage those in the same PR.

**Enables / depends on**

Lets postinst-upgrade-watchdog-2's new regression case actually gate merges.

**Reviewer: what was re-checked**

Read .github/workflows/quality.yml in full, .pre-commit-config.yaml, .beads/hooks/pre-commit, CONTRIBUTING.md:41, deny.toml:32-91, e2e.yml:141-148, release.yml:65-74, justfile:22-28 and :63-72, dist/ci/install-tool.sh. grep of .github for fmt, deny, machete, gitleaks, taplo, test-install, postinst-regressions, lint-suppressions-tests returns nothing; the only `--locked` is in mobile.yml:62-63. quality.yml's rust job installs `components: clippy` only (:83) and runs `just clippy` and `just test`. CONTRIBUTING.md:41 says `just ready` 'runs the checks CI runs: formatting, lints and tests'; CI checks no formatting, and `just ready` runs the mutating `just fmt`. `git config --get core.hooksPath` is empty in this checkout, which demonstrates the mechanism: this agent session has no hook chain. The hook file hard-codes INSTALL_PYTHON=/home/mamba/... (falls back to `pre-commit` on PATH, else exits 1). deny.toml: 14 advisory ids, 9 past their own 'Review by' date on 2026-12-23 (RUSTSEC-2026-0009 and -0192 by 2026-08-01; -0194/-0195 by 2026-09-01; RUSTSEC-2024-0436, 2026-0206, -0190, -0173, -0097 by 2026-10-01), including the anyhow and rand unsoundness entries. tests/install/postinst-regressions.sh (643 lines) is referenced only by justfile:110-115. Nightly is continue-on-error (e2e.yml:148). The .deb is assembled only in release.yml:73-74. AGENTS.md:32-33 states the gap but no lat.md/spec/solutions entry gives a reason; not dispositioned in specs/017.

**Reviewer: corrections**

dist/ci/install-tool.sh only knows just, cargo-deb and minisign, so 'installed through the existing checksum-verified install-tool.sh' means adding cargo-deny and cargo-machete entries with pinned digests first. rust-toolchain.toml already lists rustfmt as a component, but the workflow uses dtolnay/rust-toolchain with an explicit component list, so rustfmt must be added there. `cargo deny check` itself should pass (the ignores are in place); only the proposed date check would go red.

**Reviewer: assessment of the proposal**

Works and is cheap. Order by certainty: (a) `cargo fmt --all -- --check`, lint-suppressions-tests and the deny.toml review-date check are trivially safe; (b) cargo-deny needs network for the advisory DB, which is fine on GitHub runners but will make the job fail on newly published advisories unrelated to the PR, so consider running advisories on a schedule and bans/licenses/sources on PRs; (c) postinst-regressions.sh spawns real zombies and reads /proc and may need a run or two to stabilise on a hosted runner (the Vulkan guard variant needs Docker); (d) adding --locked to shared recipes would also affect local use, so a CI-only variable or separate recipe is the right shape. Dropping cargo-test/cargo-clippy from the per-commit hook is a workflow decision for the maintainer, not part of the fix. None of this is validated by compiler or tests; it is validated by a CI run.

## gpui-fork-no-patch-artifact-5: gpui-retained vendors 70,641 lines to carry a ~930-line change with no machine-readable patch, no rebase procedure, and no gate over the local code

- **Lane:** maintainability (Fork as liability (third_party); lens 1 pin known in many places)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Interest 4/5, Exposure 2/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `Cargo.toml:3-8 (workspace exclude), 117-127 (three rev pins), 249-256 ([patch] sections)`
- `third_party/gpui-retained/README.md:5-47 (provenance, 'Lint these packages with --lib, as the project's gates do', prose list of local changes)`
- `third_party/gpui-retained/Cargo.toml (127 lines, hand-flattened upstream workspace manifest, 13 rev pins)`
- `third_party/gpui-retained/gpui_wgpu/src/wgpu_renderer/retained_gpu.rs (423 lines, fork-only)`
- `third_party/gpui-retained/gpui_wgpu/src/gpu_timing.rs (223 lines, fork-only)`
- `deny.toml:57-91,117-121,134 (six ignore blocks and two skip groups waiting on 'when the gpui pin moves')`

**Evidence**

I diffed the fork against cargo's checkout of the pinned rev (~/.cargo/git/checkouts/zed-*/f96212f): gpui/src differs in 2 files (+140/−3: scene.rs, window.rs); gpui_wgpu/src in 5 files plus 2 new ones (+779/−11, 646 of those lines in the two new files); gpui/Cargo.toml has a 133-line diff from inheritance flattening; docs/examples/tests were deleted. That ~930-line delta is recorded only as seven prose bullets in the README. The pin (zed v1.12.0, f96212f2) has not moved since the client was built on it in July; the fork was added in one commit (1bab7cef, 2026-09-16) and never touched since. The rev string is typed in 22 places across 6 tracked non-doc files (root Cargo.toml ×3, fork manifest ×13, three tools/*-spike manifests ×5, NOTICE) plus the separate alacritty fork rev in crates/scribe-client/Cargo.toml:21. deny.toml carries 8 advisories and all duplicate-version skips with the note 'review when the gpui pin moves', 6 of them past their review date. The README claims the project's gates lint the fork with `--lib`; grep of justfile, .github, .pre-commit-config.yaml and tools/*.sh finds no reference to gpui-retained, and the directory is excluded from the workspace, so `cargo clippy --workspace`/`cargo test --workspace` never see it. The two fork-only files contain no `#[test]`.

**Why it matters**

Moving the GPUI pin, which is the stated exit for a growing list of security exceptions, means re-copying two upstream crates, re-deleting examples/tests and their manifest targets, re-flattening the workspace manifest by hand, and re-applying changes to seven files from a prose description, with no way to tell afterwards whether a hunk was lost. The longer the pin sits, the larger the upstream drift under those seven files (window.rs, scene.rs and wgpu_renderer.rs are upstream hot spots), so the cost compounds while nothing in the repo measures it. Separately, a texture cache with budget, eviction and revision-admission rules ships in the default-on render path with no unit tests and outside every lint gate.

**What the auditor ruled out**

Read the full README: the copy (rather than a git fork) is deliberate so that 'the Cargo checkout is not modified' and builds stay offline/reproducible; that goal is compatible with keeping a patch file next to the copy. Looked for a rebase runbook in lat.md/rendering.md, lat.md/client.md, specs/016 spec.md:317 (pin record) and docs/solutions: none. README mentions probe counters and bounded visual checks, so the retained path has some E2E coverage; the gap is unit-level and lint-level. Did not review the vendored code itself, per the rubric.

**Proposed change**

(1) Commit `third_party/gpui-retained/scribe.patch` (the `diff -ruN` of src trees against upstream at the pinned rev) and `third_party/gpui-retained/UPSTREAM` containing the rev. (2) Add `tools/vendor-gpui.sh <rev>`: export `crates/gpui` and `crates/gpui_wgpu` from the cargo git checkout (or a shallow clone) at <rev>, drop docs/examples/tests/benches and their manifest targets, regenerate the flattened manifest by substituting the rev, apply scribe.patch, and rewrite the rev in root Cargo.toml and the spike manifests. A failed hunk is then the precise rebase to-do list. (3) Add a no-network CI/pre-commit check `tools/vendor-gpui.sh --verify` that reverse-applies scribe.patch and compares file hashes against a committed `UPSTREAM.sha256` manifest, so an edit to the fork that is not reflected in the patch fails. (4) Add `cargo clippy --manifest-path third_party/gpui-retained/Cargo.toml -p gpui_wgpu --lib` to the Linux CI job to make the README's claim true, and put unit tests for the cache admission/eviction rules in retained_gpu.rs (pure logic, no GPU). (5) Record the rebase cadence in lat.md/rendering.md.

**Pinned by**

`--verify` reproducing the current tree byte-for-byte from upstream f96212f2 + scribe.patch is the characterization test. Existing visual suites (tests/e2e/visual/terminal-images-frame-stability.sh and the retained-layer probe counters) cover runtime behaviour.

**Enables / depends on**

Makes a GPUI pin bump a bounded task, which in turn retires 8 deny.toml advisory ignores and the skip-tree.

**Reviewer: what was re-checked**

Read third_party/gpui-retained/README.md, root Cargo.toml:1-9, :117-127, :244-256, deny.toml:57-135, lat.md/architecture.md:391-405, lat.md/rendering.md:158-164, specs/016 spec.md:317-321. Reproduced the diff against cargo's checkout (~/.cargo/git/checkouts/zed-a70e2ad075855582/f96212f): gpui/src differs in scene.rs and window.rs (+140/-3); gpui_wgpu/src differs in cosmic_text_system.rs, gpui_wgpu.rs, shaders.wgsl, wgpu_context.rs, wgpu_renderer.rs plus new gpu_timing.rs and wgpu_renderer/ (+779/-11). Tree is 70,641 lines; retained_gpu.rs 423, gpu_timing.rs 223, fork manifest 127. `git log -- third_party/gpui-retained` is the single commit 1bab7cef (2026-09-16). The rev string occurs 22 times in tracked non-doc files (fork manifest 13, root Cargo.toml 3, three spike manifests 5, NOTICE 1). grep of justfile, .github, .pre-commit-config.yaml, tools/ and docker/ for gpui-retained returns nothing, while README:22-23 and lat.md/rendering.md:163-164 both say the packages are linted with --lib 'as the project's gates do'. Neither fork-only file contains #[test] or #[cfg(test)]. No rebase runbook in lat.md, specs/016 or docs/solutions; spec.md:319-321 only says the project 'must be prepared to vendor/fork'. The fork also falls short of the repo's own convention: architecture.md:395 says each third_party entry carries a README with fork delta and a DEPENDENCY-TREE.txt, and neither that section nor a DEPENDENCY-TREE.txt covers gpui-retained.

**Reviewer: corrections**

Of the 8 advisory ignores tied to the gpui pin (rustybuzz, anyhow, proc-macro-error2, rand, zvariant, zbus_names, zvariant_derive, chrono), 4 are past their review date as of 2026-12-23, not 6: the zbus trio is due 2027-01-01 and chrono 2027-03-01. The README's own status section still says 'Keep the experiment opt-in' while its first line and Cargo.toml:251-252 say the path is on by default, a further sign the directory's documentation is not maintained against the code.

**Reviewer: assessment of the proposal**

Split it. High value and cheap now, while the upstream checkout at the pinned rev is on disk: commit the src diff as a patch file plus an UPSTREAM rev file, and write the five-step rebase procedure into the README. That alone turns a rebase into 'apply patch, fix rejected hunks'. The `tools/vendor-gpui.sh` generator and the sha-manifest `--verify` gate are tooling for a tree that has been touched once in its life and whose pin has not moved since July; that is speculative until a rebase is actually scheduled, and the manifest flattening (133-line Cargo.toml diff, 13 pins) is the part least likely to script cleanly. Adding `cargo clippy --manifest-path third_party/gpui-retained/Cargo.toml -p gpui_wgpu --lib` to CI is unverified: the fork is its own workspace with its own lock and target dir, so it is a second full GPUI build per CI run, and nobody has shown it passes under -D warnings with the copied lint table; either prove it once or correct the README/lat.md sentence instead. Unit tests are feasible only for the pure `Admission` state (retained_gpu.rs:44-97); budget and eviction live inline in the wgpu-coupled prepare_retained_layers (:108-320) and would need extraction first.

## postinst-duplicates-rust-6: postinst re-implements in root-run bash what the user-level binaries already know, and carries one-shot migrations with no sunset; its main flow has no test

- **Lane:** maintainability (Root-run shell complexity that belongs in the Rust binary; lens 1 hand-mirrored Rust↔shell; lens 6 migration code that never dies)
- **Reviewer verdict:** Partially confirmed; value 3/5; effort L; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 2/5, confidence 4/5; effort L; risk medium; behaviour-preserving: no

**Locations**

- `dist/debian/postinst:232-287 (find_beads_cli / diagnose_beads_cli) vs crates/scribe-server/src/beads_board.rs:41-50,785-803 (SYSTEM_BD_DIRS, bd_search_dirs)`
- `dist/debian/postinst:605-635 (pi_integration_enabled: bash TOML scan 'matching TerminalAiIntegrationConfig's Rust default')`
- `dist/debian/postinst:1172-1239 (three near-identical Claude/Codex/Pi setup blocks) vs crates/scribe-client/src/hook_setup.rs:1-73 (same scripts run at client startup; Claude/Codex macOS-only, Pi on every platform)`
- dist/debian/postinst:480-603 (is_hex_color, normalize_hex_color, mix_hex_colors, migrate_prompt_bar_config) vs crates/scribe-common/src/config.rs:180 (`alias = "prompt_bar_bg"`)
- `dist/debian/postinst:385-478,915-948,1161-1170 (legacy workspace-notes cleanup and its safety flags)`
- `dist/debian/postinst:311-337 (compute_server_runtime_generation hashes function bodies, including the notes-cleanup functions)`
- `dist/debian/postinst:906-1242 (configure main flow)`
- `tests/install/postinst-regressions.sh:23-27 (everything from the SERVER_RUNTIME_GENERATION line onward is stripped before sourcing)`

**Evidence**

Three shell copies of Rust-owned knowledge: the `bd` search-directory list (five home-relative dirs and six system dirs typed in both languages, for an advisory message printed at install time); the default and section semantics of `terminal.pi_integration`; and the decision to run setup-{claude,codex}-hooks.sh / setup-pi-extension.sh, which hook_setup.rs already makes at client startup, its module doc saying the shared path exists 'so Linux can repair installs whose maintainer script lacked a target user and behavior cannot drift between platforms'. Two migrations run on every `configure` forever: an 87-line TOML line-rewriter with colour-mixing arithmetic for a key renamed in April (fdf4c7b4), which the config loader also accepts through a serde alias, and ~110 lines that delete `workspace_notes.toml` for a feature removed by early August (795fa9a8), together with six WORKSPACE_NOTES_* flags threaded through the upgrade state machine. Test coverage by exhaustive grep of the harness: 0 references each to migrate_prompt_bar_config, mix_hex_colors, delete_workspace_notes_data, attempt_workspace_notes_cleanup, cold_restart_server; the 336-line main flow is cut off before sourcing. The file has 30 commits over the repo's life; recent ones are fixes to this flow (762f805d, f09fa0b0, 04f52aa2, 795fa9a8, 81bc37a2). The flavor table (slug / server binary / client binary) is typed in postinst:7-29, preinst, prerm, postrm and Rust's `scribe_common::app` identity. Because compute_server_runtime_generation hashes `declare -f` output of the notes-cleanup functions, editing or deleting that dead migration forces a server hot-reload on every user's next install.

**Why it matters**

A change to bd discovery, to the Pi integration default, or to hook installation must be made twice in two languages with no test tying them together; a root process rewrites a user's config.toml through regexes that no test exercises; and every future edit to the upgrade state machine has to reason about six extra flags that exist only for a finished one-time cleanup. The only way to find out that an edit broke the configure flow is a real package upgrade on a live session.

**What the auditor ruled out**

The notes cleanup is deliberately careful (delete as the target user, re-scan /proc, refuse on symlinks) and its /proc-record helpers are reused by the live path (wait_for_server_process_records_exit after handoff, postinst:1006), so those helpers stay; only the cleanup itself is a candidate. Checked lat.md for a documented sunset of either migration: none (grep for workspace_notes / migrate_prompt_bar in lat.md returns nothing). The colour migration does more than the alias (it re-mixes two colours), so removing it changes results for users upgrading directly from a pre-April build; that is the stated trade. Installing hooks at package time gives a working integration before first launch; moving it to startup repair delays it to the first client start, which macOS already accepts. Constitution check: nothing here needs a live `--upgrade`.

**Proposed change**

In order of safety: (1) Delete find_beads_cli/diagnose_beads_cli; the server already reports bd absence on the board (behaviour-preserving apart from one install-time line). (2) Remove the `#[cfg(target_os = "macos")]` gate on the Claude/Codex branch of `hook_setup::repair_ai_hooks_on_startup` so Linux repairs at startup like macOS, then delete postinst:1172-1239, pi_integration_enabled and ai_setup_target_known; the config default lives only in Rust. (3) Give each migration an explicit sunset: a `# sunset: remove after <version>` header and a CI date/version check; remove migrate_prompt_bar_config and its three helpers now (alias covers loading), and remove the workspace-notes cleanup plus its six flags at the next release after one more cycle, bumping WORKSPACE_NOTES_MIGRATION_REVISION handling out of compute_server_runtime_generation in the same change. (4) Wrap the remaining configure body in `main_configure()` and its upgrade branch in `upgrade_running_server()` above the cut line so tests/install/postinst-regressions.sh can drive the state machine with stubbed systemctl/pgrep. (5) Source the flavor table from one `dist/debian/flavor.sh` fragment concatenated into the four scripts at package time, or leave as is. Net: roughly 400 of 1,244 root-run lines removed.

**Pinned by**

Existing: the `pi_integration_enabled` and setup-pi-extension cases in tests/install/postinst-regressions.sh move to Rust tests beside crates/scribe-client/src/hook_setup.rs (it already has script-discovery tests at ~340). New: harness cases for the extracted `upgrade_running_server` (unchanged binary → no restart; changed → spawn; failure with live predecessor → prompt/defer). tests/install/dev-package-smoke.sh pins the package payload.

**Enables / depends on**

Needs ci-gates-gap-4 so the harness runs in CI; step (4) is shared with postinst-upgrade-watchdog-2.

**Reviewer: what was re-checked**

Read dist/debian/postinst:5-41, 225-345, 380-400, 476-640, 906-1244; crates/scribe-server/src/beads_board.rs:41-50 and 780-803; crates/scribe-client/src/hook_setup.rs:1-266; tests/install/postinst-regressions.sh:1-40 and its function inventory; specs/018-remove-workspace-notes/plan.md:461-471. Confirmed: the harness cuts the file at the SERVER_RUNTIME_GENERATION assignment (:26) so the 336-line configure flow is never executed by any test; zero harness references to migrate_prompt_bar_config, mix_hex_colors, delete_workspace_notes_data, attempt_workspace_notes_cleanup, cold_restart_server; the bash TOML scan for terminal.pi_integration (:605-635) duplicates Rust's `pi_integration_enabled` (hook_setup.rs:211-213); the colour migration dates from fdf4c7b4 (2026-04-09) and config.rs:180 carries `alias = "prompt_bar_bg"`; the notes cleanup dates from 795fa9a8 (2026-08-02) and has no sunset; compute_server_runtime_generation (:311-337) hashes delete_workspace_notes_data and attempt_workspace_notes_cleanup, so editing them flips the stamp. Refuted or weakened parts: (a) the bd search-dir duplication is an anti-finding. Both copies were introduced in one commit (b21b7673) and neither has changed since (`git log -S` on the list contents), the lists already differ deliberately (Rust has three macOS dirs), and the shell copy is labelled 'Advisory only' at :263-264; there is no co-change evidence and no stability risk. (b) Step 2 is not 'remove the cfg gate'. The Rust Claude/Codex path depends on macOS-only `bundled_resources_dir()` (exe/../Resources, hook_setup.rs:75-81), returns early for the dev identity, and runs the setup script only when `needs_claude_setup`/`needs_codex_setup` detect a missing session_end hook or skill file (:239-266). postinst instead reruns both setup scripts unconditionally on every configure (:1178-1212), which is what refreshes hook and skill content on upgrade. Switching Linux to the macOS model silently stops that refresh unless a version stamp is added. Only the Pi block is genuinely redundant: `repair_pi_extension_if_enabled` already runs on Linux at every packaged start, discovers /usr/share/<slug> and reruns unconditionally (:193-236). (c) 'Runs on every configure' for the notes cleanup is specified behaviour (specs/018 plan.md:461-471), so it is deliberate; the valid residue is that no removal condition was ever recorded.

**Reviewer: corrections**

postinst has 28 commits in history (not 30), 10 since July. The flavor case block is in postinst, preinst and prerm; I found no APP_SLUG table in postrm. find_beads_cli and diagnose_beads_cli ARE covered by the harness (postinst-regressions.sh:604-625), so deleting them also deletes passing tests. The Claude and Codex blocks lack the `ai_setup_target_known` guard that the Pi block has (:1217), which is a real inconsistency the finding did not mention.

**Reviewer: assessment of the proposal**

Keep the parts with a mechanism, drop the rest. Worth doing: step 4 (wrap the configure body and the upgrade branch in functions defined above the cut line so the harness can drive the state machine with stubbed systemctl/pgrep); this is the prerequisite for testing the watchdog fix in postinst-upgrade-watchdog-2 and is the highest-value item here. Also worth doing: delete the Pi block and the bash pi_integration_enabled, since startup repair already covers Linux (behaviour delta: extension appears at first client start rather than at install; the harness cases at :428-461 go with it). Record a removal condition for both migrations rather than deleting now: removing migrate_prompt_bar_config changes results for anyone upgrading straight from a pre-April build (the serde alias loads the key but does not re-mix colours), and removing the notes cleanup strands workspace_notes.toml for users who skipped the intervening releases; both are product decisions. Removing the hashed notes functions flips server-runtime-generation once, which forces one hot reload on the next install; harmless in practice because releases change the binary anyway, but it must be a conscious step. Do not do step 1 (bd list) or step 2 as written. Step 5 (flavor.sh fragment concatenated at package time) adds a build step to four maintainer scripts for a table that has not changed; skip. Nothing here is compiler-verifiable; it is root-run shell on the live-upgrade path.

## Examined and found sound

- tools/check-no-new-lint-suppressions.sh + lint-suppressions-allowlist.txt: 12-line allowlist, 8 commits, has its own regression test; the hand-edited baseline is small and each line is an explicit decision. Sound (only gap: its test script runs nowhere, covered in ci-gates-gap-4).
- tools/e2e-stage.sh: delegates staleness to cargo and stages atomically via temp dir + rename; the comment records why the earlier mtime heuristic was removed. Sound.
- justfile e2e_image_inputs_hash / e2e-image-current (143-219): image label guard added after a stale-image false pass (61ebb255); CI computes the same hash with `just --evaluate`. Sound single source.
- CI image build duplicated between e2e.yml (build-push-action) and `just docker-func/docker-visual`: intentional for GHA layer caching; both take the label from the same just variable and `_ensure-e2e-image` reuses loaded images. Acceptable.
- apt dependency list repeated in quality.yml, e2e.yml, release.yml and CLAUDE.md, and toolchain 1.95.0 repeated in rust-toolchain.toml, five workflow steps and two Dockerfiles: real duplication but changes rarely (toolchain bumps); not worth a finding.
- cargo-deb stable/dev asset lists duplicated in crates/scribe-server/Cargo.toml (24 entries each) and again in dist/macos/build-dmg.sh: inherent to cargo-deb variants replacing `assets` wholesale; drift happened twice (41c088dc, ce46effd) but tests/install/dev-package-smoke.sh now compares payloads. Watch, not a finding.
- deny.toml structure (skip-tree with owner/reason per entry, sources allow-list scoped to zed-industries and one proptest repo): well reasoned; the only problem is unenforced review dates, folded into ci-gates-gap-4.
- Cargo features: only scribe-remote-core defines features (tls, client), both used by server/dev-deps; workspace lints centralised. Nothing unused found.
- third_party/unix-ancillary ([patch.crates-io], 627 lines, used at handoff.rs:783 and 1010): justified by an upstream Apple compile break and gives OwnedFd-safe SCM_RIGHTS under the workspace's unsafe ban. Zero churn. Note only: rustix (already a direct dependency with the `net` feature) offers the same safe API, so the fork could be dropped if it ever needs maintenance; not worth touching the handoff path for today.
- third_party/icy-sixel-decoder and image-png-decoder: plain path dependencies with recorded DEPENDENCY-TREE.txt and licenses, no [patch]; not examined further per the rubric.
- compute_server_runtime_generation (postinst:311-337): hashing `declare -f` output to force a hot-reload when launch-critical script behaviour changes is unusual but documented in lat.md/server.md and does what it says.
- dist/debian/preinst, prerm, postrm: short, exact-path PID capture via /proc/<pid>/exe, no logic worth moving.
- dist/ci/inject-version.sh and release.yml: version comes from the tag, artifacts minisigned, Android signing job has a read-only token. Releases build without --locked because the injected version rewrites workspace entries in Cargo.lock; external deps stay pinned. Acceptable.
- tools/gpui-*-spike and tools/mobile-client-spike: look like dead spikes but are referenced as runnable probes by lat.md/test.md:474-498, lat.md/architecture.md:163 and specs/016 spike reports; zero churn. Left alone (they do add five more places the GPUI rev is typed, counted in finding 5).
- CLAUDE.md statements that are stale but harmless: PR smoke list (CI now also runs workspace-transfer, four drag suites and both Beads contracts) and 'beads-board-contract (not in ready/CI)' (it is in both `just ready` and quality.yml).

## Not covered

tools/release-me is a git submodule that is not checked out here (empty directory), and no release.sh exists in the tree, so the release-bump tooling itself was not examined. Not read in depth: dist/macos/build-dmg.sh and dist/ci/sign-notarize-macos.sh (skimmed asset copies only), dist/ci/build-android-apk.sh, .github/actions/mobile-toolchain, docker/entrypoint-visual.sh beyond its header and env knobs (587 lines, 7 fix commits since July; may deserve its own look), docker/entrypoint-func.sh, tools/perf-ab-rig/run-perf-ab.sh (67 KB shell, 11 commits), dist/setup-*-hooks.sh, dist/ai-hook-*.sh, dist/shell-integration/*, dist/pi-extension.ts, and the .impeccable contract generator/checker. Nothing was built or run except the two read-only ratchet scripts in --working-tree/--gate mode and `rustfmt --check`; cargo deny / cargo machete were not run, so the current advisory and unused-dependency state is unknown (the nine expired review dates are from reading deny.toml, not from a scan). The watchdog finding is from reading both sides of the contract; I did not reproduce a >30 s restore. The fork delta was measured against cargo's local checkout of the pinned rev for the src trees only.
