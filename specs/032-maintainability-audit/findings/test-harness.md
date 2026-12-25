# Audit findings: test-harness

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Three test layers, each with its own state model.

(1) crates/scribe-test (21.8k lines, one bin). daemon.rs is a long-lived stand-in client: one server socket, `Arc<Mutex<DaemonState>>` (per-session ring buffer, replay view, single-slot `last_*` reply caches) plus 9 `Notify`s; CLI subcommands (main.rs clap, cmd_socket.rs `DaemonRequest`/`DaemonResponse`) talk to it over a second Unix socket. share_tap.rs is a recording/injecting proxy, lan_peer.rs a real mTLS peer, workspace_transfer.rs a multi-peer protocol scenario. 19 `terminal_image_*`/decode/framing/ipc_fixtures modules (~11.5k lines) are in-process probes against scribe-server/scribe-pty/scribe-client library seams that write JSON evidence; none opens a socket or spawns a process.

(2) Inline Rust tests: server ipc_server.rs `mod tests` (120 tests, plus tests/*.rs submodules, one `IpcServerState` fixture builder), client main.rs `mod tests` (106 tests on pure helpers), all `use super::*`. Run by `just test` in CI on Linux and macOS.

(3) Shell E2E: tests/e2e/func (about 35 scripts), tests/e2e/visual (74 scripts, about 25k lines), 22 top-level tests/e2e/*.sh evidence gates. Rig state lives in docker/entrypoint-visual.sh, selected by env vars passed from about 65 hand-written `docker run` recipes in the justfile; outputs go to a persistent ./test-output bind mount.

CI: quality.yml runs clippy and cargo test; e2e.yml gates PRs on 11 scripts; nightly `just e2e` (func/ only) and `e2e-all-visual` (visual/ only) run with continue-on-error; native-macos-metal.yml is workflow_dispatch only.

## test-harness-unrun-gates-1: 19 in-process probes and the only golden wire fixture run in no automatic pipeline; the fixture gate was red for about two months unnoticed

- **Lane:** stability (8 test-suite drag / 6 wire evolution (golden bytes not enforced))
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 4/5, confidence 5/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-test/src/ipc_fixtures.rs:84-139 (verify: hard-fails on remote version or hex drift)`
- `crates/scribe-test/src/ipc_fixtures.rs:216-283 (insert_local_fixtures: local_hello_new / local_welcome_new)`
- `tests/e2e/fixtures/terminal-images/ipc.json (golden messagepack_hex)`
- `tests/e2e/terminal-image-ipc.sh (only caller of the verifier)`
- `crates/scribe-test/src/terminal_image_accounting.rs:558-625 (run/run_probe: pure in-process)`
- `crates/scribe-test/src/main.rs:722-736 (probe subcommand dispatch)`
- justfile:754-769 (e2e: inventory is `find tests/e2e/func` only)
- `justfile:852 (e2e-all-visual: inventory is tests/e2e/visual only)`
- `.github/workflows/native-macos-metal.yml:3-4 (workflow_dispatch only)`
- `.github/workflows/quality.yml (no test-install step)`
- `tests/install/postinst-regressions.sh:1-40`

**Evidence**

All 19 probe modules (terminal_image_*.rs, client_replay, client_scene, kitty_decode, sixel_decoder, framing_probe, ipc_fixtures; about 11.5k lines) contain zero socket connects and zero `Command::new`. They exercise library seams directly, but as subcommands of the scribe-test binary, so `cargo test` never runs them (the crate has 4 `#[test]`s in total). Their shell wrappers sit at tests/e2e/*.sh, which neither aggregate scans, and the PR smoke list does not name them. The one other entry point is the manual macOS workflow.

Receipt: `git show b3cff891^:tests/e2e/fixtures/terminal-images/ipc.json` has `remote_protocol_version` 11 while protocol.rs at that commit says 13, and its `local_hello_new` lacks `tab_transfer` (encoder side added in 99435b1e, 2026-10-30) and `lan_approval_dismiss` (117b0716). `verify()` returns Err on either mismatch, so the gate was failing from fe1d8559 (2026-10-21) until b3cff891 (2026-12-19), across at least three wire-changing commits.

Same class elsewhere: 4b3629f4 says the PR smoke job 'reached its tests for the first time' four months after the workflow landed and exposed four test defects; 425bea7b repaired a visual recipe where 'every phase was unreachable'. tests/install/postinst-regressions.sh (643 lines, offline) covers dist/debian/postinst (10 commits, 6 fix-commits) and is also in no workflow.

**Why it matters**

A Hello/Welcome field or REMOTE_PROTOCOL_VERSION change needs a manual `just docker-func && just e2e-func terminal-image-ipc.sh` to notice golden-byte drift. Nobody is prompted to run it, so the fixture goes stale and the gate stops distinguishing an intended change from an accidental wire break.

The same holds for image accounting, scheduler, handoff and replay invariants. crates/scribe-server/src/terminal_image_state.rs has 16 commits since July and only 3 inline tests; its real coverage is these probes.

**What the auditor ruled out**

lat.md/terminal-images.md 'Evidence Index' (lines 1154-1195) and lat.md/test.md 'Terminal Image Release Gate' document these as on-demand release evidence run via `just e2e-func <name>`. That is intent for the evidence files, not a reason to keep the assertions out of CI.

I grepped every probe module for socket, process and sleep use (one sleep in transfer_lifecycle; no live-server dependency). I grepped justfile, .github, tools and docker for `terminal-image-`; only the release-gate assembler and the visual scripts are referenced. I confirmed HEAD is currently consistent (fixture 14, constant 14). Not tracked in .beads/interactions.jsonl.

**Proposed change**

Add crates/scribe-test/tests/probes.rs: one `#[test]` per probe that runs `env!("CARGO_BIN_EXE_scribe-test")` with the same arguments as its tests/e2e wrapper (fixtures from `CARGO_MANIFEST_DIR/../../tests/e2e/fixtures/terminal-images`, evidence into a per-test temp dir, `XDG_CONFIG_HOME` set to a temp dir as terminal-image-settings.sh already does) and asserts exit 0. Process isolation stays identical to the Docker entry points and no probe code moves.

Start with `terminal-image-ipc`, since that puts the golden bytes on every PR on Linux and macOS, then add the other 18. Keep the shell wrappers for evidence publication.

Separately add `just test-install` to quality.yml's Linux job after confirming it runs unprivileged on a runner, and make the `just e2e` inventory include tests/e2e/*.sh or move those scripts under func/.

**Pinned by**

The probes are themselves the pin; the new tests/probes.rs only asserts their exit status. Regenerating the golden stays `scribe-test terminal-image-ipc --dump`.

**Enables / depends on**

Once the probes run under cargo, the ten `*_for_validation` constructors and four `storage_validation_*` fault fields on the production `TerminalImageProcessPolicy` (crates/scribe-server/src/terminal_image_state.rs:1011, 1060-1273) could later move behind a test-support feature. They are public only because the tests live in another crate.

**Reviewer: what was re-checked**

Re-read crates/scribe-test/src/ipc_fixtures.rs:84-108 (verify returns Err on a remote version mismatch or any hex drift) and :216-243 (local_hello_new literal). tests/e2e/terminal-image-ipc.sh is an 11-line exec wrapper behind the SCRIBE_E2E_SANDBOX guard. justfile:754-769 builds the `just e2e` inventory from `find tests/e2e/func -maxdepth 1` only, and :852 does the same for tests/e2e/visual; a grep of justfile, .github, tools and docker for `terminal-image-` finds only the release-gate assembler (justfile:282-298) and visual scripts. .github/workflows/e2e.yml PR smoke and nightly name none of the top-level scripts. The only other caller is tests/native-macos/terminal-images-metal.sh:125-142, reached only from the workflow_dispatch-only native-macos-metal.yml:3-4. All 18 probe modules have zero socket connects and zero Command::new (one sleep, in terminal_image_transfer_lifecycle.rs). The crate has 4 tests (daemon.rs:2583, main.rs:1006, share_tap.rs:258 and :272).

Historical receipt verified: `git show b3cff891^:tests/e2e/fixtures/terminal-images/ipc.json` has remote_protocol_version 11 and a 12-key local_hello_new (prefix 0x8c, no tab_transfer or lan_approval_dismiss), while protocol.rs at that commit says 13. The fixture file was untouched between 8b6eb595 (2026-09-24) and b3cff891 (2026-12-19).

Extra evidence the auditor did not cite: justfile:282-286 and lat.md/test.md:7568-7572 say the release gate 'must follow a green `just e2e`', but `just e2e` produces none of the evidence files that gate reads, so the documented chain does not hold either. `just test-install` (justfile:110-111) appears in no workflow or pre-commit hook. Nothing in .beads/interactions.jsonl, specs/017 or specs/022 tracks this.

**Reviewer: corrections**

- There are 18 Rust probe modules, not 19 (12 terminal_image_* plus client_replay, client_scene, kitty_decode, sixel_decoder, framing_probe, ipc_fixtures). The 19th wrapper, terminal-image-contract.sh, is a Python check.
- The modules total about 14.8k lines, not 11.5k.
- The red window started at 99435b1e (2026-10-30), which added tab_transfer to the encoder without regenerating the golden. fe1d8559 has author date 10-21 but commit date 12-16 and is a descendant of 99435b1e. The gate was red for about 7 weeks, not a full two months.
- binary_output is skip_serializing_if false (protocol.rs:1158), so it never enters the golden bytes.
- dist/debian/postinst has 28 commits in total and 4 fix-commits since July, not 10 and 6.

**Reviewer: assessment of the proposal**

Workable, and subprocess isolation is the right call: terminal_image_state.rs:1031-1039 holds process-wide OnceLock scheduler and policy, so in-process #[test]s would share state across probes.

Risks to plan for:
- `cargo test --workspace` gains a link of the non-test scribe-test binary (it pulls in scribe-client/GPUI and scribe-server) on both CI platforms.
- The probes have only ever run from release builds. Debug-profile runtime and memory, especially for the 4k-line accounting probe, are unmeasured, so start with the ipc probe and time the rest before adding them.
- Evidence output must go to per-test temp dirs (see docs/solutions/runtime-errors/parallel-restore-tests-share-scratch-state.md).
- terminal-image-settings needs XDG_CONFIG_HOME, which dirs ignores on macOS.

A smaller first step gets the golden bytes on every PR: a single #[test] inside ipc_fixtures.rs calling `verify(CARGO_MANIFEST_DIR/../../tests/e2e/fixtures/terminal-images/ipc.json, tmp, false)`. ipc_fixtures has no global state, and this needs no extra binary link.

Adding tests/e2e/*.sh to the `just e2e` inventory is a one-line find change, but nightly is continue-on-error, so it would not block anything. test-install on CI needs a check that its zombie and root-invocation cases pass unprivileged.

## test-harness-hello-mirror-2: About 60% of daemon.rs's recent commits are compiler-forced mirror edits: the 14-field Hello literal copied 5 times outside production and a 40-variant ignore list

- **Lane:** maintainability (1 change amplification / duplicated protocol knowledge)
- **Reviewer verdict:** Partially confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 5/5, confidence 5/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-test/src/daemon.rs:244-285 (unused_server_message! macro, 40 variants)`
- `crates/scribe-test/src/daemon.rs:419-434 (observe_ci_run Hello literal)`
- `crates/scribe-test/src/daemon.rs:594-616 (run Hello literal)`
- `crates/scribe-test/src/daemon.rs:699-756 (MessageDispatch::dispatch exhaustive routing)`
- `crates/scribe-test/src/daemon.rs:815-967 (sub-dispatchers re-match with wildcard arms)`
- `crates/scribe-test/src/workspace_transfer.rs:99-114 (Peer::connect Hello literal)`
- `crates/scribe-test/src/ipc_fixtures.rs:228-243 (local_hello_new literal)`
- `crates/scribe-server/src/ipc_server/tests/ci_delivery.rs:3-20 (hello())`
- `crates/scribe-common/src/protocol.rs:1100-1160 (ClientMessage::Hello definition)`

**Evidence**

I classified the last 30 commits touching daemon.rs by diff content. 18 contain only edits the compiler demanded, with no harness decision:
- 7 add `<capability>: false` to the Hello literals (459a4f00, 7fc17fae, 350505dc, 8b6eb595, 99435b1e, 117b0716, 872925f5). Each also edits ipc_fixtures.rs and usually workspace_transfer.rs, so one capability costs 4-5 harness lines in 3 files.
- 10 append a variant to the ignore list (d153bc60, 875421d1, a0925513, 7fc17fae, 350505dc, 4f1fd571, 99affb79, 8f3dc632, fe1d8559, 117b0716).
- 4 add a `None`/`false`/`..` to another ClientMessage/ServerMessage literal.

This is the measured coupling: daemon.rs co-changes with protocol.rs 17 times, ipc_server.rs 18, client main.rs 18.

Of 79 ServerMessage variants the daemon does real work for about 20; 40 are in the macro and about 19 have debug-only 'ignored by test daemon' arms. Each routed variant is named twice (top-level group, then sub-dispatcher), and the sub-dispatchers end in `other => debug!` anyway.

**Why it matters**

Every new Hello capability or ServerMessage variant, which is the most common protocol change in this repo, fans out to three scribe-test files and one server test file with edits that are always 'false' or 'ignore'. The harness is then in every protocol PR's diff and conflict surface, and a harness literal is one more place to get a default wrong (for example `ai_background_wait: pi_provider_capability()`).

**What the auditor ruled out**

daemon.rs:752 documents the exhaustive match as deliberate ('new variants force a routing decision'). I checked how often that decision was anything but 'ignore': 2 of the last 12 additions (BeadsIssueWriteResult, BeadsEpicGraph), and both were promoted by the feature commit that needed them (51ad8949, 2ea03588), so the forced stop did not surface them.

I checked for an existing capability struct to reuse (only the server-internal `HelloClaim` at ipc_server.rs:5612). `ClientMessage::Hello` is an enum variant, so `..Default::default()` is unavailable today. `LegacyClientMessage`/`LegacyServerMessage` and the `HelloWithoutX` enums are frozen snapshots and are not part of this finding.

**Proposed change**

Step 1, no wire change: in scribe-common protocol.rs add a plain non-serialized `pub struct HelloCapabilities` (the 13 non-id fields, `#[derive(Default, Clone)]`) and `impl ClientMessage { pub fn hello(window_id: Option<WindowId>, caps: HelloCapabilities) -> Self }`.

The production client (crates/scribe-client/src/main.rs:18059) keeps naming every field so the compiler still stops there. The five non-production sites become `ClientMessage::hello(id, HelloCapabilities { ci_run_bar: true, ..Default::default() })`. A new capability then touches protocol.rs, the client and the server only.

Step 2, a judgment call against the comment at daemon.rs:752: replace `unused_server_message!` and the debug-only arms with one `other => trace!(?other, ...)`, leaving `dispatch` as a single match over the roughly 20 variants the daemon records.

**Pinned by**

tests/e2e/fixtures/terminal-images/ipc.json `local_hello_new` golden bytes (once finding 1 runs it); protocol.rs tests `old_hello_and_welcome_default_pi_provider_to_false`, `old_hello_and_welcome_default_agent_api_to_false`, `hello_without_join_intent_defaults_to_false`; func/smoke.sh for the daemon handshake.

**Enables / depends on**

Shrinks daemon.rs's conflict surface before any protocol.rs or ipc_server.rs split; pairs with finding 1 so the golden Hello bytes are checked when the constructor changes.

**Reviewer: what was re-checked**

The duplication is real. Full 14-field ClientMessage::Hello literals sit at crates/scribe-test/src/daemon.rs:419-434 and :594-616, workspace_transfer.rs:99-114, ipc_fixtures.rs:228-243 and crates/scribe-server/src/ipc_server/tests/ci_delivery.rs:3-20; the definition is at protocol.rs:1100-1160. The numstat of the last 30 daemon.rs commits shows 18 with five or fewer changed lines; 117b0716 is exactly one macro line plus two `lan_approval_dismiss: false`, and 8f3dc632 is four macro lines. coupling.txt confirms 17/18/18 co-changes.

The cost is overstated, though. Each edit is one to four compiler-forced lines that cannot be forgotten. The site comment at daemon.rs:752 ('Keep ignored frames exhaustive so new variants force a routing decision') makes the exhaustive match documented intent, so step 2 is a by-design disagreement, not a defect. ipc_fixtures.rs local_hello_new is the golden-bytes fixture: a new serialized capability changes its bytes and forces an ipc.json regeneration whatever the constructor looks like, so that site is not real savings.

**Reviewer: corrections**

- unused_server_message! lists 37 variants, not 40 (daemon.rs:243-283). The dispatch routes 42, and 37 + 42 = 79.
- There are 16 'ignored by test daemon' debug arms, not about 19.
- The auditor missed four more full Hello literals in protocol.rs tests (protocol.rs:3099, 3222, 3302, 3385), so there are 9 non-production literals. Those four are in the file being edited anyway.
- ci_delivery.rs already wraps its literal in a `hello()` helper with one caller pattern.
- The example given as a default-risk (`ai_background_wait: pi_provider_capability()`) is a deliberate harness decision with a comment at daemon.rs:611, which argues for the compiler stop, not against it.

**Reviewer: assessment of the proposal**

Step 1 as written adds a public HelloCapabilities struct and constructor to scribe-common purely so tests can use `..Default::default()`. That widens production API for test convenience and creates a second, non-serialized mirror of the Hello field list in protocol.rs. tools/check-parity-inventory.sh:497 and check-reachability.sh:247 parse protocol.rs but only extract enum variants, so they are unaffected.

A smaller alternative with most of the payoff: a crate-local helper in scribe-test (for example `fn harness_hello(window_id, HarnessCaps { .. })` in ipc.rs) used by the three runtime sites (daemon x2, workspace_transfer). Leave ipc_fixtures explicit, since it is the golden, and leave ci_delivery's existing helper. A capability then costs one harness line instead of three.

Step 2 should be dropped or left to the owner; it removes a deliberate guard for a saving of one line per new variant.

A mistyped default in the helper compiles and is caught only by Docker e2e (daemon handshake, ci-run-bar), not by cargo test.

## test-harness-visual-rig-contract-3: A visual script's rig lives in a justfile recipe the script cannot see; 22 of 24 shared-pane scripts and all 26 wire-tap scripts never verify it, and the wire record is never truncated

- **Lane:** maintainability (1 duplicated source of truth (script / recipe / mapping) + 8 test-suite drag)
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 4/5, confidence 4/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- `justfile:301-331 (generic e2e-visual: passes no rig env)`
- justfile:358-746 (about 55 per-script `docker run` recipes carrying SCRIBE_SHARED_PANE / SCRIBE_SHARE_TAP / TEST_TIMEOUT / SCRIBE_EXTRA_CONFIG)
- `justfile:776-857 (script-to-recipe mapping table and inventory diff)`
- `docker/entrypoint-visual.sh:320-335 (start_share_tap: record path, no truncation)`
- `docker/entrypoint-visual.sh:439-534 (rig branches on SCRIBE_SHARED_PANE / SCRIBE_SHARE_TAP)`
- `crates/scribe-test/src/share_tap.rs:195-212 (record_frame: create + append)`
- `tests/e2e/visual/share-control.sh:129-148 (welcome_field reads the first Welcome in the file)`
- `tests/e2e/visual/mouse-reporting.sh:26-35 ('Requires the shared-pane rig' only as a comment)`
- `tests/e2e/visual/agent-indicator.sh:9-10 (one of two scripts that check)`

**Evidence**

I parsed the justfile mapping: 74 visual scripts; 24 map to a recipe passing SCRIBE_SHARED_PANE=1 and 26 to one passing SCRIBE_SHARE_TAP=1. Only agent-indicator.sh and agent-consent-dialog.sh assert the pane rig; no script asserts the tap.

Recipes pass 25 distinct `-e` keys. The same script-to-rig fact is written three times: the script's header comment, its recipe, and the mapping row.

docs/solutions/environment/the-generic-e2e-runner-drops-a-recipe-s-env.md records the resulting false bug report: mouse-reporting.sh run through the generic recipe attached to a different pane and 'reproduced on several commits'. Its fix was a rule ('use the script's own recipe'); mouse-reporting.sh still has no guard.

The same doc notes share-wire.jsonl 'still held a previous suite's frames'. That is structural: share_tap appends, the entrypoint never truncates, ./test-output is a persistent bind mount, and only 9 of the 26 tap scripts truncate the record themselves. Three other docs/solutions/environment entries concern the same rig (stale image, shared image tag, fail-before proof).

**Why it matters**

Adding or changing a visual test means editing the script, a recipe and the mapping row. Running a script any other way (generic recipe, new aggregate, CI matrix) silently selects a different rig and yields confident wrong failures.

Concrete stale-record path: share-control.sh takes WIN and SELF from the first Welcome in /output/share-wire.jsonl. In `just e2e-all-visual`, or any local run after another tap recipe, that Welcome can belong to an earlier script's client, so the injected ShareRoster names a window that no longer exists. Scripts that scan the whole record with assert_client_frame can equally pass on a previous run's frames.

**What the auditor ruled out**

The mapping table is guarded against inventory drift (justfile:852-857), and `e2e-image-current` closed the stale-image hole, so those parts are sound. I checked whether the entrypoint or share_tap truncates the record (grep for share-wire, `: >` and rm in docker/*; only server.log and result.log are truncated). I checked that `SESSION` is exported on both entrypoint branches, so `${SESSION:?}` in mouse-reporting.sh does not detect the wrong rig. I could not run the nightly to observe share-control.sh; the stale-Welcome path is from reading the code.

**Proposed change**

Three steps, each independently shippable.

(a) One line in start_share_tap: `: >"$SHARE_WIRE_RECORD"` before launching the tap, plus `rm -f /output/share-wire.jsonl` when the tap is off.

(b) Add tests/e2e/visual/lib.bash with `require_rig shared-pane|tap|settings-app ...` that exits 99 with the recipe name when the env is missing; call it at the top of the 24 + 26 scripts.

(c) Move the rig declaration into the script as a parsed header (`# rig: shared-pane tap timeout=300 config=mouse-reporting-config.toml`) and have one `e2e-visual` recipe derive the `-e` flags from it. That deletes about 55 recipes and the mapping table, and `e2e-all-visual` becomes a loop over the inventory.

**Pinned by**

`just e2e-all-visual` summary (test-output/e2e-visual-summary.jsonl) before and after. For (c), a dry-run mode that prints the derived `docker run` line per script, diffed against today's recipes.

**Enables / depends on**

Finding 6 (shared helper library) uses the same lib.bash; a CI matrix over visual scripts becomes possible once the rig is declared by the script.

**Reviewer: what was re-checked**

I parsed justfile:776-851 myself: 74 mapping rows, 24 mapped to recipes carrying SCRIBE_SHARED_PANE=1, 26 to recipes carrying SCRIBE_SHARE_TAP=1, 12 to the generic e2e-visual; 25 distinct `-e` keys. The generic recipe (justfile:301-331) forwards only TEST_TIMEOUT, RUST_LOG, SCRIBE_KEYRING and SCRIBE_GITHUB_API_URL.

Non-comment checks of the rig env exist only at tests/e2e/visual/agent-consent-dialog.sh:9 and agent-indicator.sh:9. The other 36 mentions are comments, and no script asserts SCRIBE_SHARE_TAP. mouse-reporting.sh:26-31 states the requirement only in a comment, and its `${SESSION:?}` guard is satisfied on both entrypoint branches (docker/entrypoint-visual.sh:503-504 and :535-536).

start_share_tap (docker/entrypoint-visual.sh:320-335) never truncates; the only truncations in the entrypoint are server.log (:426) and result.log (:571). share_tap.rs:195-212 opens with create+append, and ./test-output is a persistent bind mount (justfile:153). share-control.sh:129-148 takes WIN and SELF from the first server Welcome in the file.

docs/solutions/environment/the-generic-e2e-runner-drops-a-recipe-s-env.md records both the wrong-rig false bug report and the stale share-wire.jsonl trap. Its fix was a usage rule, not a guard. Not tracked in .beads or specs/017.

**Reviewer: corrections**

- 11 of the 26 tap scripts truncate the record themselves, not 9: lan-approval, layout-restore, remote-control, session-tooling, tab-drag-cross-region, tab-drag-cross-window, tab-drag-wayland, workspace-cross-window, workspace-drag-palette, workspace-drag-tearout, workspace-ipc.
- There are 61 `docker run` lines in the per-script region and 64 e2e-visual* recipes; 'about 55' is close enough.
- In `just e2e-all-visual`, session-tooling.sh truncates, then settings-trust.sh (tap, no truncation) runs before share-control.sh. So the stale-Welcome path exists in the nightly ordering unless settings-trust's settings app sends no Welcome. That was not observed, only read.

**Reviewer: assessment of the proposal**

(a) is safe. start_share_tap is called exactly once per container, before the client launches (entrypoint-visual.sh:471 and :546), and no script restarts the tap, so truncating there cannot destroy frames a test needs. It also makes the 11 per-script truncations redundant but harmless.

(b) is low risk and addresses the documented false bug report directly. The exit code should match the existing sandbox sentinel convention (exit 99).

(c) is the risky part and I would not bundle it. Recipes carry more than env: the beads recipe uses a different image, two recipes mount .impeccable/mocks files, one adds --cap-add, some have pre-steps (e2e-pi-extension-harness) or image-current dependencies, and e2e.yml names per-script recipes directly. A comment-header mini-DSL parsed by just is a new format to maintain, and the mapping table is already guarded against inventory drift (justfile:852-857).

(a) plus (b) give most of the payoff at S effort. None of it is checkable by cargo; it needs Docker visual runs, and the nightly is informational.

## test-harness-daemon-waits-4: scribe-test daemon correlates replies through single 'last seen' slots and check-then-notified waits: attach confirmation is vacuous after any earlier SessionCreated

- **Lane:** stability (3 invariant by convention + 4 concurrency (Notify lost wakeup))
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 2/5, Likelihood 4/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-test/src/daemon.rs:159-187 (DaemonState last_workspace_id / last_session_created)`
- `crates/scribe-test/src/daemon.rs:209-235 (WaitNotifiers: 9 Notify)`
- `crates/scribe-test/src/daemon.rs:1647-1712 (handle_create_session: clears both slots before sending)`
- `crates/scribe-test/src/daemon.rs:1718-1746 (handle_attach_session: no clear)`
- `crates/scribe-test/src/daemon.rs:1749-1796 (wait_for_workspace_id / wait_for_session_created: return None on timeout without re-check)`
- `crates/scribe-test/src/daemon.rs:1151-1164 (handle_session_created: notify_waiters)`
- `crates/scribe-test/src/daemon.rs:2068-2099 (handle_wait_output loop, one of 11 hand-rolled deadline loops)`
- `crates/scribe-test/src/main.rs:847 (multi-thread Runtime::new for the daemon)`
- `tests/e2e/func/cold-restart.sh:56-60`
- `tests/e2e/func/failure-server-down.sh:37-48`

**Evidence**

`last_session_created` is cleared at exactly one place (daemon.rs:1673, the create path). `handle_attach_session` calls `wait_for_session_created`, which returns whatever is in the slot.

In cold-restart.sh phase 5, `session attach $S1; attach $S2; attach $S3` runs in one daemon: the second and third calls return S1's id immediately, before the server has confirmed anything, and the script prints 'PHASE 5 PASS: re-attached all three sessions'. A denied attach of S2 would be reported as success.

failure-server-down.sh:38-42 carries the workaround in prose: 'Restart the client so no prior SessionCreated is cached, then attempt to adopt...'.

Separately, all 9 notifiers use `notify_waiters()` (no stored permit, per tokio 1.54.1 notify.rs docs) and all 11 wait sites check state, drop the lock, and only then create `notified()`, on a multi-thread runtime. Nine sites re-check after the timeout, so a lost wakeup costs only the remaining timeout. Two (1766, 1791) return None, so `session create` can report 'timed out waiting for SessionCreated' after 5 s although the frame arrived.

daemon.rs has 17 fix-commits; 7e2335be ('adopt freshly created sessions instead of re-attaching') was in this exact path.

**Why it matters**

Each new request/reply command must remember to clear the right slot before sending and to hand-write its own deadline loop. Beads commands later added a sequence counter (9a6f7610) because 'last seen' was not enough; session and workspace paths did not get it.

Requests are handled on concurrently spawned tasks (daemon.rs:1223) and, in the shared-pane rig, the GPUI client's own tab creation also produces SessionCreated for the daemon's window. So the single slot can be satisfied by someone else's event.

**What the auditor ruled out**

I read all 11 wait sites and every assignment of the two slots (grep `last_session_created|last_workspace_id`). I confirmed the runtime flavor (Runtime::new, not current_thread), and that tokio guarantees delivery only to `Notified` futures already created when `notify_waiters` runs. The lost-wakeup window is narrow (the waiter thread normally wins); I rate that part low-likelihood. The vacuous attach is deterministic.

fresh-create-geometry.sh:35 attaches a session it just created, so there the stale id equals the requested id and the result is right by accident; its `wait-idle 500` covers the missing confirmation. I found no docs/solutions or lat.md entry describing this as intended.

**Proposed change**

In daemon.rs replace `WaitNotifiers` with one `tokio::sync::watch::Sender<u64>` bumped by every dispatch handler. Add `async fn wait_until<T>(state, rx, deadline, f: impl Fn(&DaemonState) -> Option<T>) -> Option<T>` that marks the receiver seen, evaluates `f` under the lock, then awaits `changed()`. `watch` cannot lose an update and the predicate is always re-checked. Port the 11 loops to it.

Replace the slots with counters: `SessionState.created_frames: u32` and a `workspace_infos: u64`. Create and attach capture the count before sending and wait for `created_frames` of that specific session id (or the workspace counter) to advance. Attach then returns the id it asked for or times out.

**Pinned by**

func/cold-restart.sh, func/attach-lossless.sh, func/failure-server-down.sh (its phase-4 daemon restart becomes unnecessary and can be removed as the proof), func/fresh-create-geometry.sh, func/smoke.sh. Add a unit test beside `shared_ci_observer_projects_fanout_as_read_only` that feeds `dispatch_server_message` SessionCreated(A) and asserts an attach wait for B does not complete.

**Enables / depends on**

Removes about 150 lines of duplicated deadline loops and 9 struct fields from the hottest harness file.

**Reviewer: what was re-checked**

`last_session_created` is written at crates/scribe-test/src/daemon.rs:1161 on every SessionCreated and cleared only at :1673, on the create path. handle_attach_session (:1718-1746) sends AttachSessions and calls wait_for_session_created (:1774-1796), which returns whatever is in the slot. After any earlier SessionCreated in the daemon's lifetime, attach returns that stale id immediately. session.rs:124-138 prints the 'confirmed' id without comparing it to the requested one.

tests/e2e/func/cold-restart.sh:56-60 attaches S1, S2 and S3 in one fresh daemon, so the second and third attaches are unconfirmed. failure-server-down.sh:38-42 documents the workaround in prose ('Restart the client so no prior SessionCreated is cached').

All notifier wakes use notify_waiters, and 11 wait sites follow check, drop lock, then `notified()` (lines 1441, 1460, 1523, 1559, 1766, 1791, 1933, 2097, 2164, 2211, 2509) on a multi-thread runtime (main.rs:847). Only 1766 and 1791 return None on timeout without a final re-check.

Practical severity is low. In cold-restart.sh, phase 6 (:62-68) sends to and waits on each session, so a genuinely failed attach is still caught one phase later; the defect is a misleading phase-5 PASS and a wrong printed id, not a missed product bug. The lost-wakeup window is a few instructions wide, between the unlock and the `notified()` call, because tokio's Notified snapshots the notify_waiters counter at creation.

**Reviewer: corrections**

- The claim that the shared-pane GPUI client's own tab creation can satisfy the daemon's slot is plausible but was not demonstrated; I did not verify it.
- 'A denied attach of S2 would be reported as success' is true for the attach command itself, but the next phase's wait-output on S2 would fail, so the script as a whole would not pass.
- The Beads sequence counter (beads_sequence, daemon.rs:185) exists as described.

**Reviewer: assessment of the proposal**

The watch-channel rewrite is sound but larger than the defect warrants: it touches every wait path of the harness that all Docker e2e depends on, and only func/visual runs validate it.

A fix of about ten lines covers the deterministic bug:
- In handle_attach_session, clear last_session_created before sending and require the confirmed id to equal the requested id (otherwise keep waiting or return an error).
- At 1766 and 1791, replace `return None` on timeout with `continue`, so the loop re-checks state and exits through the existing `remaining.is_zero()` branch.

That makes failure-server-down.sh's daemon restart unnecessary and can be pinned by a unit test beside the existing #[tokio::test] at daemon.rs:2583.

The per-session counter idea is right if concurrent requests ever matter; scripts are sequential today. Consolidating the 11 loops into one wait_until helper is optional cleanup, not required for correctness. This is a behavior change (attach gets stricter), so run every script that calls `session attach` (13 call sites) once.

## test-harness-ambient-config-5: Unit tests that start sessions read the developer's real ~/.config/scribe/config.toml at four points; one flag was pinned after an incident, three are still ambient

- **Lane:** stability (8 test-suite drag (non-hermetic tests) / recurring bug class in docs/solutions)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 2/5, Likelihood 3/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/ipc_server.rs:9572-9577 (load_shared_scrollback_state)`
- `crates/scribe-server/src/ipc_server.rs:9594-9596 (load_clipboard_policy_snapshot)`
- `crates/scribe-server/src/ipc_server.rs:11840-11858 (load_preserve_ai_scrollback_setting / load_scrollback_lines_setting)`
- `crates/scribe-server/src/session_manager.rs:2234-2240 (env_persistence_enabled)`
- `crates/scribe-server/src/ipc_server.rs:17783-17856 (test helper live_session_with_sink; single pin at 17846-17852)`
- `crates/scribe-common/src/app.rs:146-148,177-179 (config_dir via dirs::config_dir, no override)`
- justfile:61-62 (test: bare `cargo test --workspace`)
- `.pre-commit-config.yaml:61-66 (cargo-test hook, same)`

**Evidence**

docs/solutions/environment/server-tests-read-the-live-user-config.md: a settings change (`preserve_ai_scrollback = false`) turned `suppressed_ai_ed3_forwards_filtered_output_without_scroll_bottom` red on main with no commit. Because pre-commit runs `cargo test --workspace` and `--no-verify` is refused, it 'blocked every further commit in the repository' while two wrong theories were chased.

The fix (05cc12b) stores `true` into one atomic in one helper. The same session-start path still calls `load_config()` for `scrollback_lines`, `clipboard_policy` (ipc_server.rs:9477) and `env_persistence.enabled` (session_manager.rs:515). There is no .cargo/config.toml, and neither `just test` nor the hook sets XDG_CONFIG_HOME.

The harness already knows the remedy: tests/e2e/terminal-image-settings.sh runs its probe under `XDG_CONFIG_HOME="$CONFIG_ROOT"` for exactly this reason.

**Why it matters**

Any developer or agent with a non-default `terminal.scrollback_lines`, `clipboard_policy` or `env_persistence` setting gets test behaviour that differs from CI, and any future test asserting on those paths fails only on such machines. CLAUDE.md's 'SINGLETON COLLISION' note makes that configuration the normal case on a machine with Scribe installed. The failure presents as flake or as 'the last commit broke it'.

**What the auditor ruled out**

I checked for an existing isolation layer: no .cargo/config.toml `[env]`, no XDG handling in justfile, pre-commit or quality.yml, and no override hook in `current_config_dir()`. I confirmed the three remaining reads sit on the path the test helpers build (`load_shared_scrollback_state` at 9244, `ClipboardBurstState::new(load_clipboard_policy_snapshot())` at 9477, `env_persistence_enabled()` at session_manager.rs:515).

I did not find a test that currently asserts on those three values, so today this is latent rather than failing. CI is unaffected because runners have no user config. On macOS `dirs::config_dir()` ignores XDG_CONFIG_HOME, so an env-only fix covers Linux developers only.

**Proposed change**

Smallest fix at the harness boundary: add tools/cargo-test-hermetic.sh that creates a temp dir, exports `XDG_CONFIG_HOME` and `XDG_STATE_HOME` under it (and `HOME` on macOS), then execs `cargo test --workspace "$@"`. Point `just test` and the pre-commit `cargo-test` entry at it, then delete the single-flag pin at ipc_server.rs:17846-17852 as the proof.

Do not use `.cargo/config.toml [env]`: it would also redirect `cargo run` and change the documented dev-run behaviour.

**Pinned by**

`ipc_server::tests::suppressed_ai_ed3_forwards_filtered_output_without_scroll_bottom` passing with the pin removed while `preserve_ai_scrollback = false` is set in the real user config (the incident's own reproduction).

**Enables / depends on**

Lets finding 1's probe tests, including terminal-image-settings, run under plain `just test` without per-test env plumbing.

**Reviewer: what was re-checked**

crates/scribe-server/src/ipc_server.rs:9572-9577 seeds two atomics from load_preserve_ai_scrollback_setting and load_scrollback_lines_setting (:11840-11858). Both call scribe_common::config::load_config(), which reads current_config_dir()/config.toml (config.rs:2294-2313) via dirs::config_dir() with no override (app.rs:146-148). :9594-9596 does the same for clipboard_policy, and session_manager.rs:2234-2240 for env_persistence.enabled.

The test helper pins only preserve_ai_scrollback (ipc_server.rs:17846-17852, with a comment naming the incident). justfile:61-62 and .pre-commit-config.yaml:61-66 run bare `cargo test --workspace`; there is no .cargo directory, and no XDG handling in justfile, pre-commit or workflows.

docs/solutions/environment/server-tests-read-the-live-user-config.md matches the description, including the 'blocked every further commit' consequence. Its Rule section prescribes per-helper pinning, which is convention-only and has already left three values unpinned.

This is latent today: I found no test asserting on the three remaining values, and CI is unaffected.

**Reviewer: corrections**

- No factual errors found in the cited locations.
- The incident fix is recorded in the doc as commit 05cc12b / bead scribe-boug, so the incident itself is tracked and closed; the generalisation is not tracked.
- The server calls load_config() in 12 places, 5 of them in ipc_server.rs; the four cited are the ones on the session-start path.

**Reviewer: assessment of the proposal**

The Linux XDG wrapper works: dirs honours an absolute XDG_CONFIG_HOME and XDG_STATE_HOME there, and no test asserts on the real home path.

Three problems with the proposal as written:
- Overriding HOME on macOS before exec'ing cargo breaks rustup and cargo home resolution unless CARGO_HOME and RUSTUP_HOME are pinned to their current values first. Drop that part or handle it explicitly; otherwise macOS developers stay exposed.
- The wrapper covers only `just test` and the pre-commit hook. Direct `cargo test -p scribe-server`, the common agent and developer invocation, still reads the live config. So do not delete the pin at ipc_server.rs:17846-17852 as 'proof'; keep it, because the two defend different entry points.
- The pre-commit entry gates every commit, so a broken wrapper blocks the whole repo. Keep it trivial.

An invocation-independent alternative is to pin the other three values in live_session_with_sink and the session_manager test helper, as the doc's rule says. That covers all entry points and macOS, but stays convention-based. Doing both is cheap.

## test-harness-shell-helper-drift-6: Visual scripts re-declare the same X11 helpers 25-78 times each with drifted bodies; the post-focus settle time has six values, 18 of them equal to the production debounce

- **Lane:** maintainability (1 duplicated decision across copies + 8 sleeps as synchronization)
- **Reviewer verdict:** Partially confirmed; value 2/5; effort L; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 3/5; effort L; risk medium; behaviour-preserving: no

**Locations**

- `tests/e2e/visual/ai-task-label.sh:66-76 (focus: sleep 0.3)`
- `tests/e2e/visual/cold-restart.sh:96-104 (focus: 'Past the X11 focus guard's 300 ms reactivation debounce', sleep 0.8)`
- `tests/e2e/visual/ci-run-bar.sh:41-54 (focus: xwininfo because 'openbox reparents the window')`
- `tests/e2e/visual/clipboard-osc52.sh:219-232 (focus: xdotool getwindowgeometry)`
- `crates/scribe-client/src/x11_focus.rs:30 (REACTIVATION_DEBOUNCE = 300 ms)`
- `tests/e2e/visual/relaunch-common.bash:9-145 (partial shared lib, 3 users)`
- `tests/e2e/visual/agent-visual-common.bash:8-36 (partial shared lib, 3 users)`
- `tests/e2e/visual/share-control.sh:78-126 (count_client / assert_client_frame python heredocs)`

**Evidence**

Function definitions across tests/e2e visual and func scripts: `fail` 78, `focus` 45, `find_window` 39, `shot` 36, `send_keys` 33, `count_log` 27, `wait_for_log_growth` 25, `launch_client` 11, `wait_for_client_exit` 11, `count_client` 9. Hashing bodies shows `focus` has more than 8 distinct variants, `wait_for_log_growth` 8, `send_keys` 7.

The settle sleep inside focus helpers is 0.3 in 18 copies, 0.4 in 2, 0.5 in 14, 0.6 in 4, 0.8 in 16, 1.0 in 1. Fourteen scripts carry the comment that it must exceed the client's 300 ms reactivation debounce; the 0.3 copies sit exactly on it.

Window geometry comes from `xwininfo` in 13 files (several commenting that xdotool is wrong under openbox reparenting) and from `xdotool getwindowgeometry` in 34. The suite has 1,094 `sleep` lines.

Copies do change together: 453f2e33 edited 61 scripts to add one sentinel line. Three partial common files already exist, each used by 2-8 scripts, and a3c66ccf and 9521a7e7 show consolidation is already the direction.

**Why it matters**

A rig-level fact (focus debounce length, reparented geometry, XTEST versus XSendEvent, how to wait on a log) is learned in one script and fixed there. The other 20-40 copies keep the old behaviour, so the same flake class is rediscovered per script. See docs/solutions/conventions/e2e-click-targets-need-measured-not-ink-counting-offsets.md and the geometry fixes in 02defd74 and e97ecf4f.

A change to the client's debounce constant or window decoration requires auditing 45 hand-rolled helpers.

**What the auditor ruled out**

The rubric says to report duplication only when copies must change together. The evidence for that is the 61-file sentinel commit, the debounce comment in 14 scripts tying the value to one production constant, and the two geometry sources with comments stating one is wrong under this window manager.

The debounce only triggers on an inactive-to-active transition, so `sleep 0.3` is not always a bug; I rate confidence 3. Some variants legitimately differ (settings window versus terminal window, global WID versus local), so the shared helper needs parameters and not every copy can collapse to one body. Scripts are bind-mounted (docs/solutions/environment/e2e-recipes-mount-tests-so-shell-only-changes-skip-the-image-build.md), so a shared file under tests/e2e needs no image rebuild.

**Proposed change**

Create tests/e2e/visual/lib.bash (the same file as finding 3's `require_rig`) owning: `fail`, `find_window [class]`, `focus_window <wid>` with one `FOCUS_SETTLE_S=0.8` constant documented against x11_focus.rs, `window_client_geometry <wid>` (the xwininfo form), `shot`, `send_keys`, `count_log`, `wait_for_log_growth`, and the wire-record readers (`count_frames`, `assert_client_frame`, `welcome_field`) as one small python file.

Migrate in batches by rig, shared-pane scripts first, deleting local definitions only where the body hash matches the canonical one; leave genuinely different variants local. Fold relaunch-common.bash and agent-visual-common.bash into it.

**Pinned by**

Each migrated script's own recipe, plus the `just e2e-all-visual` summary diff. The settle-time change (0.3 to 0.8) is the one intended behaviour change and only lengthens waits.

**Enables / depends on**

Needs finding 3 step (b) for the shared file; afterwards the 1,094 fixed sleeps can be replaced by `wait_for_log_growth`-style polls in one place at a time.

**Reviewer: what was re-checked**

I recounted definitions across tests/e2e/visual and func: fail 73, focus 45, find_window 39, shot 36, send_keys 33, count_log 27, wait_for_log_growth 25, launch_client 11, wait_for_client_exit 11, count_client 9. Hashing whitespace- and comment-normalised bodies gives 26 focus variants, 11 for wait_for_log_growth, 7 for send_keys and 9 for find_window.

Inside focus(), the settle sleep is 0.3 in 18 copies. crates/scribe-client/src/x11_focus.rs:30 sets REACTIVATION_DEBOUNCE to 300 ms, and :86-106 suppresses keyboard input for that long after an inactive-to-active transition. tests/e2e/visual/cold-restart.sh:96-104 says the sleep must exceed it and uses 0.8, while ai-task-label.sh:66-76 uses 0.3. So one rig fact is encoded inconsistently.

Three partial common files exist: relaunch-common.bash (3 users), agent-visual-common.bash (3) and tab-geometry-common.bash (8).

What is weaker is the claim that the copies must change together. Since July only about five commits touched nine or more visual scripts (453f2e33, 3ca897f3, 791f59b0, 7976d37b, 100e0f2a), and only 453f2e33 was a pure boilerplate edit. No failure is attributed to the 0.3 s copies; the auditor's own confidence is 3.

**Reviewer: corrections**

- `fail` has 73 definitions, not 78.
- My focus() settle distribution is 0.3 x18, 0.8 x12, 0.5 x8, 0.6 x2, 0.4 x2, none x3 (the auditor's 0.5 x14 and 0.8 x16 probably count sleeps outside focus()).
- The debounce is mentioned in about 20 files, not 14.
- xwininfo appears in 14 files and getwindowgeometry in 41.
- 453f2e33 changed 65 files in total, 41 of them under tests/e2e/visual.
- The sleep count is about 1,110.
- A third shared file, tab-geometry-common.bash with 8 users, was not listed in the locations.

**Reviewer: assessment of the proposal**

A lib.bash is the right direction and needs no image rebuild, since scripts are bind-mounted. A mass migration of 45-plus scripts is the problem: only about 7 visual scripts gate PRs and the nightly is continue-on-error, so regressions in the other 60-odd would land silently. That is the same failure mode as 425bea7b, where a recipe was dead for weeks.

Many variants differ on purpose (settings versus terminal window class, global WID versus lookup, fail() bodies that dump script-specific logs; fail has 55 distinct bodies), so the achievable collapse is far smaller than the definition counts suggest. Lengthening 18 focus sleeps is a behavior change that also needs TEST_TIMEOUT headroom checked per recipe.

Smaller step with most of the value: create lib.bash holding focus_window with a single documented FOCUS_SETTLE_S, the xwininfo geometry reader and require_rig (from finding 3). Adopt it in new scripts, in the 18 scripts whose focus() uses 0.3, and opportunistically whenever a script is next touched; no big-bang migration. Run each migrated script through its own recipe. Nothing here is checkable by cargo.

## Examined and found sound

- Server inline test fixtures (ipc_server.rs:19672-19704 `transfer_server_state`): `IpcServerState` is built by struct literal in exactly one test helper, reused by tests/ci_delivery.rs, so adding a server-state field costs one test edit.
- Sleeps in Rust inline tests: 2 in about 6k lines of ipc_server.rs tests, 1 each in tests/session_observer.rs, handoff_tests.rs and client main.rs tests; synchronization is by socket reads and channels, not timing.
- ipc_server.rs test split: tests/*.rs child modules (agent_compat, ci_delivery, remote_pty, session_graphics, session_input, session_observer) already exist and use `use super::*`, so tests can follow code into child modules without widening privacy.
- `LegacyClientMessage`/`LegacyServerMessage` duplicated verbatim in ipc_fixtures.rs:67-82 and workspace_transfer.rs:54-69, plus the `HelloWithoutX` enums in protocol.rs tests: frozen snapshots of old schemas that must not co-change with the live type.
- justfile `e2e-all-visual` mapping table versus script inventory: drift is caught by the diff at justfile:852-857, so a new script cannot be silently left out of the nightly.
- Stale-image false greens: closed by `e2e-image-current` (justfile:197-208) hashing all image inputs; every specialized recipe depends on it.
- PR CI running only 11 E2E scripts with the rest nightly and informational: deliberate and documented in CLAUDE.md and lat.md.
- scribe-test depending on the scribe-client and scribe-server libraries (Cargo.toml comments): the daemon reuses production `CiRunBars`/`CiBarModel`, the replay view uses the real terminal core and lan_peer uses the real `LanTls` builder, so the harness does not carry a second implementation of those.
- Client main.rs inline tests (106 tests from line 21737): the ones sampled target pure geometry helpers through `super::*` with `@lat:` back-references; I found no fixture duplication or internal-state literals that would block moving code to child modules.
- CLI-to-daemon layering (main.rs clap, cmd_socket.rs DaemonRequest, daemon.rs handler): a new harness command touches 3-4 files, but each edit carries real content and none is a mirrored default.

## Not covered

Nothing was executed (read-only, no cargo or docker), so the stale-Welcome path in share-control.sh, the Notify lost-wakeup window and the cargo-test suitability of each probe come from reading code, not from observation.

Not read in depth: crates/scribe-server/src/handoff_tests.rs (974 lines); the bodies of framing_probe.rs, kitty_decode.rs, sixel_decoder.rs, client_replay.rs and most terminal_image_*.rs modules beyond their entry points; client main.rs tests past the first 70 lines; the ipc_server/tests/*.rs submodules apart from ci_delivery.rs; tests/native-macos/terminal-images-metal.sh; tests/install/dev-package-smoke.sh; docker/Dockerfile.*; tests/e2e/bin fakes; the python oracles.

The 74 visual and roughly 35 functional shell scripts (about 32k lines) were analysed by exhaustive grep and hash counts and by reading about ten of them, not line by line.

I did not check whether tests/install/postinst-regressions.sh can run unprivileged on a hosted runner, or whether any test writes into the user's real state directory.
