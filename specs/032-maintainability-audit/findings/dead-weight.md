# Audit findings: dead-weight

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Cross-cutting dead-weight lens over the whole workspace.

scribe-client is two crates in one directory: lib.rs exposes 79 `pub mod`s; the bin (main.rs, 25.5k lines) declares 11 private bin-only modules (terminal, terminal_element, ipc_bridge, pane_shell, sync_frames, the renderer probe, ...) and consumes the lib as an external crate through 182 `scribe_client::` paths. Every lib item the bin needs must therefore be `pub`, so rustc's dead_code lint cannot see lib items. tools/check-reachability.sh is a text ratchet standing in for that lint at module, ServerMessage-variant and LayoutAction granularity; its baseline reads 79/79 modules wired, 72/79 messages, 38/38 actions.

scribe-server is also lib+bin with every module `pub`. Its lib surface is consumed by scribe-test (image-state internals, image_sharing_probe) and by scribe-client (lan::identity, lan::tls, macos_proc).

Test seams compiled into shipped binaries: the client flag `--terminal-image-renderer-probe` (1,093-line bin module), the Ctrl+Shift+U / Ctrl+Shift+K demo chords in keybindings::OVERLAY_CHORDS, the server's image_sharing_probe module (128 lines), and the env-gated scribe_common::perf_probe.

Non-module `#[cfg(test)]` items in production regions are few by my count (about 15 client, 23 server). There are no `cfg(not(test))` or `cfg!(test)` branches anywhere.

Standalone tooling outside the workspace: three GPUI spike crates, tools/mobile-client-spike, tools/perf-ab-rig.

Method: a token-frequency scan of all 2,681 pub fns and 1,540 pub types/consts with test regions excluded, followed by grep and read verification of each candidate cited.

## env-store-forget-1: EnvStoreState::forget_session is #[cfg(test)]: closed sessions leak env state and a pending persist can rewrite a deleted envelope

- **Lane:** stability (test-only item masking a missing production path / lifecycle)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 3/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/env_store/mod.rs:186-209 (forget_session, #[cfg(test)])`
- `crates/scribe-server/src/env_store/mod.rs:104-116 (EnvStoreInner: baselines, deltas, statuses, schedulers)`
- `crates/scribe-server/src/env_store/mod.rs:337-357 (scheduler_for spawns persist_task)`
- `crates/scribe-server/src/env_store/mod.rs:375-470 (persist_task: exits only when its sender is removed; writes on debounce)`
- `crates/scribe-server/src/env_store/store.rs:129-156 (write_envelope get-or-creates the DEK)`
- `crates/scribe-server/src/ipc_server.rs:9987-10067 (handle_close_session: delete_envelope, no env_store parameter)`
- `crates/scribe-server/src/ipc_server.rs:10176-10186 (CloseWindow: delete_window_envelopes only)`
- `crates/scribe-server/src/ipc_server.rs:8134, 8934, 11812 (the only production drop_scheduler callers: transfer and disable)`

**Evidence**

forget_session is the only function that removes a session from all four per-session maps. Its doc says: "Will be wired into the session-close path once that integration lands; tests exercise it today". It is `#[cfg(test)]` and has zero production callers. It has not been touched since the feature commit b6b17f7f.

handle_close_session takes no env_store argument. It only calls store::delete_envelope. CloseWindow only calls delete_window_envelopes.

In production, with env persistence enabled, each closed session therefore leaves behind for the server's lifetime:
- its StartupBaseline, a full copy of the shell's exported environment as a BTreeMap<String,String>;
- its delta and status;
- if it ever saw an EnvChanged, a parked tokio task holding an Arc<EnvStoreState> and an unbounded channel.

schedule_persist's own doc claims "at which point forget_session tears down the task", which is false in production.

Second effect: PERSIST_DEBOUNCE is 100 ms. If CloseSession or CloseWindow lands inside that window after an EnvChanged, the close deletes the file and DEK. The still-alive persist_task then fires, finds current_delta still Some, and write_envelope recreates both the DEK and the sealed file for a session the user explicitly closed. The only cleanup is the startup orphan sweep, with ORPHAN_RETENTION of 30 days (gc.rs:37).

**Why it matters**

Trigger path for the leak: enable terminal.env_persistence, open and close sessions. Every one leaks its maps entries; sessions that changed env also leak a task.

Trigger path for the resurrected envelope: the shell reports EnvChanged at a prompt, then a close arrives within 100 ms (scripted or agent-API close, close-window with several panes, tab closed right after a command). The close deletes the envelope, the debounce fires, and the envelope plus keystore DEK reappear. This contradicts the T019 contract stated at ipc_server.rs:9979-9985.

The `#[cfg(test)]` attribute is what hides the gap: the unit test forget_session_also_drops_scheduler passes while the production binary does not contain the function.

**What the auditor ruled out**

- Grepped every env_store call in ipc_server.rs, hook_ingress.rs, session_manager.rs, session_exit.rs and main.rs. No production path removes from baselines or statuses. deltas are removed only by record_baseline.
- drop_scheduler is called only on workspace transfer (deliberately keeps baseline and delta) and on the enabled-to-disabled transition, and only for sessions still in the live registry.
- A server handoff starts a fresh EnvStoreState, so the leak is bounded by process lifetime, not across upgrades.
- The feature is off by default (FR-009), which limits exposure.
- specs/017-audit-findings-triage/spec.md has env items 30 and 31 (envelope-id bootstrap) but nothing on forget_session.
- No lat.md or docs/solutions mention. `git log -S forget_session` shows only the feature commit.

**Proposed change**

1. Remove `#[cfg(test)]` from forget_session.
2. Pass `&server.env_store` into handle_close_session and the CloseWindow handler.
3. In both, call `env_store.forget_session(sid).await` before delete_envelope / delete_window_envelopes. Removing the sender makes the biased `rx.recv()` arm return None, so the task exits before any later debounce.
4. To close the last race (a task already inside write_envelope), store the task's JoinHandle next to the sender in a small `struct PersistHandle { tx, task }` and await it in forget_session before the delete.
5. On the natural PTY-EOF path, which intentionally keeps the envelope, call forget_session only after one final flush.
6. Fix the stale doc on schedule_persist.

**Pinned by**

Existing: env_store::tests::forget_session_also_drops_scheduler and drop_scheduler_removes_entry.

New characterization test in ipc_server tests: record a baseline, fold an event, schedule a persist, run CloseSession inside the debounce window under tokio's paused clock, advance 150 ms, then assert the envelope path does not exist and that baselines and schedulers are empty.

**Enables / depends on**

Lets EnvStoreState's per-session state become one map of a single struct; makes the doc comments about forget_session true.

**Reviewer: what was re-checked**

Re-read crates/scribe-server/src/env_store/mod.rs:104-116, 186-209, 283-357, 375-471. forget_session is `#[cfg(test)]` (mod.rs:193) and is the only function that removes from all four maps; its doc (187-188) says it 'will be wired into the session-close path once that integration lands'. Exhaustive grep of env_store/forget_session/drop_scheduler across crates/scribe-server/src: production drop_scheduler callers are exactly ipc_server.rs:8134, 8934, 11812; nothing removes from baselines/statuses. handle_close_session (ipc_server.rs:9985-10092) has no env_store parameter and only calls store::delete_envelope (10057-10058); handle_close_window calls only delete_window_envelopes (10179). persist_task (mod.rs:386-470) exits only on rx.recv()==None; with a deadline armed and the sender still in the map it fires, current_delta is still Some (deltas are only removed by record_baseline, mod.rs:130), and store::write_envelope get-or-creates the DEK and recreates the dir+file (store.rs:129-156). So both the leak and the post-close resurrection are real. ORPHAN_RETENTION is 30 days (gc.rs:37) and the sweep also requires no snapshot to reference the launch id. Feature is off by default (config.rs:1005-1011). Not tracked: no hit for forget_session in specs/, docs/, .beads/; spec 017 items 30-33 cover envelope-id bootstrap/baseline, not teardown.

**Reviewer: corrections**

(1) The auditor's 'No lat.md mention' is wrong, in the finding's favour: lat.md/server.md:1690 states forget_session 'is called on the session-close path and drops the baseline, delta, status, and scheduler entry' - the architecture doc asserts behaviour the production binary does not contain. (2) Additional fact: StartupBaseline.vars is never read in production - baselines is only consulted via contains_key (mod.rs:149, 163); the only reader, delta.rs compute_against_baseline, is `#[cfg(test)]`. So each leaked baseline is a full raw (unfiltered, hook_ingress.rs:292-300) copy of the shell environment kept purely as an existence flag. (3) T019 contract comment is at ipc_server.rs:9978-9984. (4) The natural PTY-EOF path also never forgets, so the leak is per session ever created with the feature on, not only per closed session.

**Reviewer: assessment of the proposal**

Steps 1-3 and 6 work and are small: removing the sender makes the biased recv arm return before any later deadline, and removing the delta makes an already-fired tick skip at mod.rs:421. Problems with the rest: (a) the proposed ipc_server characterization test that asserts 'the envelope path does not exist' is not feasible as a unit test - store.rs resolves the real state dir and OS keyring, and the existing tests explicitly avoid letting the debounce fire for that reason (mod.rs:551-556); pin the in-memory outcome (all four maps empty after close, task cannot fire) in unit tests and the on-disk outcome in a Docker e2e (SCRIBE_KEYRING is already plumbed into e2e-func). (b) Step 4 (await the JoinHandle in the close path) puts keyring I/O on the close path; a locked/slow keystore would stall CloseSession - it needs a bounded timeout, or instead have persist_task re-check registration after write_envelope and delete what it just wrote. (c) Step 5 is the delicate one: today the leaked task is what flushes a pending delta after `exit`; a naive forget on PTY-EOF would cancel that flush and lose the last env change for a session that is meant to stay restorable. Recommend landing steps 1-3+6 first (S, low risk), then EOF/flush as a separate change. Cheap adjunct: since vars are never read, baselines can become a HashSet<SessionId>, which removes most of the leaked bytes and the in-memory secret copy regardless.

## demo-chords-1: Two visual-test demo chords ship ungated in the release client and swallow keystrokes

- **Lane:** maintainability (test-only surface in production / demo shipped)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 5/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/keybindings.rs:504-543 (OverlayChord, OVERLAY_CHORDS)`
- `crates/scribe-client/src/keybindings.rs:552-562 (translate_overlay_chord)`
- `crates/scribe-client/src/main.rs:13457-13500 (claim_shell_chord, open_overlay_chord with the hard-coded "export TOKEN=hunter2" ClipboardDialog and PromptId(1))`
- `crates/scribe-client/src/main.rs:13697 (the chord is claimed ahead of handle_binding and the PTY encoder)`
- `crates/scribe-client/src/main.rs:1220-1267 (AnnotationDemo and helpers)`
- `crates/scribe-client/src/main.rs:2460-2461 (TerminalView.annotation_demo field)`
- `crates/scribe-client/src/main.rs:15706-15748 (show_annotation_demo, annotation_demo_anchor)`
- `lat.md/client.md:3107-3109, 3185`

**Evidence**

OVERLAY_CHORDS hard-codes four chords with no cfg, feature or env gate. Two of them are test seams:
- `ctrl+shift+u` (AnnotationDemo) inserts a fake "no application handles ssh links" annotation into real pane state and cycles four layouts.
- `ctrl+shift+k` (ClipboardDialog) opens a modal OSC 52 confirmation with the fabricated preview "export TOKEN=hunter2" and PromptId(1).

claim_shell_chord returns true for both, so on a stock install neither chord can reach a terminal application. A kitty-keyboard-protocol binding in an editor or multiplexer on either chord is dead.

The fake dialog is harmless when answered: answer_clipboard_prompt gets None and only warns (main.rs:5800-5803).

lat.md calls these "the Ctrl+Shift+U visual-test seam" and "The spike wires two representative modals". The same lat.md section states the rule for menus: "Demo entries and test payloads must never be injected by the app; E2E tests supply their own data through real user inputs."

Receipts for the bug class:
- b0cf09df "remove demo menu actions" removed the same thing from the context menu.
- The close-dialog demo on ctrl+shift+q made the Linux close_tab default unreachable (specs/016-gpui-client-rebuild/reachability-audit.md:263). That forced the translate_overlay_chord precedence machinery and a dedicated e2e, tab-window-chords.sh.

**Why it matters**

Each demo adds permanent production state (a TerminalView field, an enum, 70+ lines), an entry in the highest-churn key-dispatch path of main.rs (224 commits), and a reserved chord that every future default binding must avoid. The existing precedence rule protects configured bindings only; it does nothing for keys meant for the PTY.

A user-facing consequence exists today: a fake secret-bearing clipboard prompt appears on a plain keypress. Because the demos are the e2e's only way to reach these paint paths, they cannot be removed without first changing the tests, so they persist.

**What the auditor ruled out**

- Read lat.md client.md "Overlay Chords Yield To Bindings" and specs/030-link-open-error.md:287, 451. The annotation demo is deliberate, because a failing opener is hard to trigger deterministically.
- No gate exists: there is no cfg, no env read, and OVERLAY_CHORDS is a plain const.
- Users of the seams: tests/e2e/visual/overlays.sh, terminal-links.sh, x11-focus-guard (lat.md/test.md:3792) for ctrl+shift+u; dialogs.sh:97 for ctrl+shift+k.
- ctrl+shift+d (the Kill Window dialog) and ctrl+shift+space (vi mode) are real features and are not part of this finding.
- Not found in .beads/interactions.jsonl.

**Proposed change**

1. Split the table in keybindings.rs: `SHELL_CHORDS` (CloseDialog, ViMode) and `TEST_SEAM_CHORDS` (AnnotationDemo, ClipboardDialog).
2. Give translate_overlay_chord a `seams: bool` argument. Fill it from a process-wide OnceLock read once in main() from an env var such as `SCRIBE_VISUAL_TEST_SEAMS=1`, next to the existing perf_probe::init_from_env call.
3. Export that variable in the visual e2e entrypoint used by overlays.sh, dialogs.sh, terminal-links.sh and x11-focus-guard.sh.
4. Follow-up that honours the lat.md rule fully: have dialogs.sh raise the clipboard dialog with a real OSC 52 write under an `ask` policy, then delete OverlayChord::ClipboardDialog.

**Pinned by**

- keybindings/tests.rs:287, the loop over OVERLAY_CHORDS; extend it to both tables.
- tests/e2e/visual/dialogs.sh phase 4, overlays.sh annotation-demo cases, terminal-links.sh:496-500, x11-focus-guard.sh.
- New unit test: with seams off, ctrl+shift+u and ctrl+shift+k translate to None and fall through to the terminal encoder.

**Enables / depends on**

Frees two chords. After the follow-up, AnnotationDemo becomes the only remaining demo in TerminalView.

**Reviewer: what was re-checked**

Re-read crates/scribe-client/src/keybindings.rs:505-563: OVERLAY_CHORDS is a plain const with four entries and no cfg/feature/env gate; translate_overlay_chord yields only to configured bindings. main.rs:13457-13501: claim_shell_chord returns true for any overlay chord; open_overlay_chord builds ClipboardDialog::new(PromptId(1), Write, Clipboard, Some("export TOKEN=hunter2")). main.rs:13681-13699: the claim runs ahead of handle_binding and the terminal encoder whenever no overlay is up. main.rs:1220-1267 (AnnotationDemo + helpers), 2460-2461 (TerminalView field), 15706-15748 (show_annotation_demo inserts a fabricated 'no application handles ssh links' annotation into real link_feedback state). answer_clipboard_prompt with None only warns (main.rs:5795-5802). Documented intent exists for the seams (lat.md/client.md:3109 'visual-test seam', 3185 'The spike wires two representative modals'; specs/030-link-open-error.md:287, 451) but nothing documents a decision to ship them ungated, and lat.md/client.md:3107 states the opposite rule for menus. Receipts hold: b0cf09df removed demo menu actions; reachability-audit.md:263 records the ctrl+shift+q demo shadowing close_tab. Not in .beads. e2e users confirmed: overlays.sh:129-147, dialogs.sh:97, terminal-links.sh:500, x11-focus-guard.sh:60.

**Reviewer: corrections**

The keybindings test is overlay_chords_stay_clear_of_the_default_bindings at keybindings/tests.rs:283-296. The seams themselves are by design (spec 030); what is unintended is the absence of a gate. Two facts the auditor missed that change the best fix: (1) tests/e2e/visual/clipboard-osc52.sh + clipboard-config.toml already raise the real clipboard confirmation modal through a real OSC 52 write under read_mode/write_mode = "prompt", so the ClipboardDialog chord duplicates coverage that already exists without a demo. (2) docker/entrypoint-visual.sh:4 already exports SCRIBE_E2E_SANDBOX=1 for every visual script; the client does not read it today.

**Reviewer: assessment of the proposal**

The env-gated split works, and an env var (not a cargo feature) is the right mechanism because e2e runs the staged release binaries - a feature would make the tested binary differ from the shipped one. Smaller/better shape: delete OverlayChord::ClipboardDialog outright and point dialogs.sh phases 4+ at the real OSC 52 path that clipboard-osc52.sh already uses (the auditor's 'follow-up' can be step 1), leaving only AnnotationDemo behind the gate; export the gate variable once in docker/entrypoint-visual.sh rather than per script. Hidden coupling: x11-focus-guard.sh relies on ctrl+shift+u being client-local so 'nothing can reach a PTY' (lat.md/test.md:3792) - with the gate off in that script the key would reach the PTY and the script's premise breaks, so all four scripts must run with the gate on. PR CI blocks only on visual/titlebar (CLAUDE.md), so overlays.sh, dialogs.sh, terminal-links.sh and x11-focus-guard.sh are nightly/informational and must be run by hand (just e2e-visual) to validate; a broken seam would not fail a PR. lat.md client.md:3109/3185 and test.md:3792/4027 need updating. Not behaviour-preserving for anyone relying on the chords, which is the point.

## client-server-dep-1: scribe-client links the entire scribe-server crate for one constructor and two macOS helpers

- **Lane:** maintainability (architecture: client depends on the most volatile crate / stale compat reason)
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/Cargo.toml:38-44 (scribe-server dependency and its comment)`
- `crates/scribe-client/src/lan_dial.rs:40-45, 126-136 (DeviceIdentity::from_der, cert_chain, signing_key, device_id_hex; LanTls, DevicePins, DeviceId)`
- `crates/scribe-client/src/settings/singleton.rs:553-562 (macos_proc_exe_path, macos_proc_args)`
- crates/scribe-server/src/lan/tls.rs:1-3 (`pub use scribe_remote_core::tls::*;`)
- `crates/scribe-server/src/lan/identity.rs:116-150 (assemble, from_der), 203 (keyring-backed load_or_generate)`
- `crates/scribe-server/src/macos_proc.rs:1-40`
- `lat.md/client.md:4381`

**Evidence**

An exhaustive grep of `scribe_server::` in crates/scribe-client/src gives exactly six lines: lan_dial.rs:31 (doc), 40, 41, 45 and singleton.rs:559, 560.

- LanTls, DevicePins and DeviceId are not server code any more. Since fe1d8559 ("add Android session client with shared remote core") scribe_server::lan::tls is a three-line re-export of scribe_remote_core::tls.
- What genuinely comes from the server is DeviceIdentity::from_der plus three accessors (pure rcgen/rustls; the keyring is only touched by load_or_generate) and two functions from the 199-line macos_proc.rs.

For that, the client's build graph contains all of scribe-server: 65,352 source lines including the 21.8k-line ipc_server.rs, plus its server-only dependencies (ammonia, pulldown-cmark, plist, mdns-sd, netdev, keyring, chacha20poly1305, minisign-verify, icy-sixel-decoder).

The Cargo.toml comment still gives the pre-extraction reason ("so the security-critical verifier ... live in ONE place") and refers to itself as another crate ("the same dependency, for the same reason, that `scribe-client` takes").

**Why it matters**

Any edit to any scribe-server source file invalidates the scribe-client lib and bin, which include the 25.5k-line main.rs and its GPUI monomorphisation, and then scribe-test. ipc_server.rs alone has 123 commits since July, and only 28 of its co-change pairs involve main.rs. So most server-only iterations of the documented dev loop (`just build`, `just restart-server`) pay a full client rebuild for nothing.

The edge also makes every `pub mod` of the server lib callable from the client. That includes lan::identity::load_or_generate and env_store::keystore, which identity.rs's own docs say the client must never use ("the client binary cannot read the keyring itself"). Only convention enforces that rule today.

**What the auditor ruled out**

- lat.md/client.md:4381 documents the link as intentional ("rather than a separate stack"). The intent is one verifier; that verifier now lives in scribe-remote-core, so the intent survives the change.
- LanTls::new (remote-core tls.rs:323) takes raw rustls cert and key types, not the server's DeviceIdentity, so nothing server-typed crosses the API.
- scribe-remote-core already has a `client` feature carrying rcgen and tls (Cargo.toml features; client.rs:73 generate_credential), so no new dependency is needed.
- scribe-common already hosts macOS FFI (macos_launchd.rs is in the unsafe allowlist).
- I could not run cargo to measure the rebuild time; the invalidation edge itself is a Cargo fact.

**Proposed change**

1. Move `DeviceIdentity` (assemble, from_der, the accessors, derive_device_id) and the crypto half of IdentityError into `scribe_remote_core::identity` behind the existing `client` feature. Keep load_or_generate, own_fingerprint and the keystore error variants in scribe-server, re-exporting the moved type so server call sites do not change.
2. Move macos_proc.rs to `scribe_common::macos_proc`. Move its line in tools/lint-suppressions-allowlist.txt with it. Re-export from scribe-server.
3. In the client, depend on `scribe-remote-core` with `features = ["client"]`, import from scribe_remote_core and scribe_common, and delete `scribe-server.workspace = true` and the stale comment.
4. Update lat.md/client.md:4381.

**Pinned by**

Existing lan_dial unit tests and server lan::identity tests (from_der derives the same device_id); scribe-test lan_peer, which uses the same LanTls; settings singleton tests. A compile of the workspace on Linux and macOS is the main check.

**Enables / depends on**

Decouples client and server build units, a prerequisite for any per-crate CI caching. Makes server-internal `pub mod`s unreachable from the client, so they can later be narrowed to pub(crate).

**Reviewer: what was re-checked**

grep of `scribe_server` under crates/scribe-client gives exactly lan_dial.rs:31 (doc), 40, 41, 45 and settings/singleton.rs:559, 560. crates/scribe-server/src/lan/tls.rs is three lines: `pub use scribe_remote_core::tls::*;` (last touched by fe1d8559). lan_dial.rs:126-136 uses only DeviceIdentity::from_der, device_id_hex, cert_chain, signing_key; LanTls::new (scribe-remote-core/src/tls.rs:323-331) takes plain rustls CertificateDer/PrivateKeyDer plus Arc<dyn DevicePins>, so nothing server-typed crosses. identity.rs:116-150 assemble/from_der are pure rcgen/rustls; the keyring is touched only from load_or_generate (203+). scribe-server/src/lib.rs exposes 38 pub mods including ipc_server and env_store, so the whole 65,352-line lib (wc confirmed; ipc_server.rs 21,787) is upstream of the client lib and bin. client Cargo.toml:38-44 comment is self-referential ('the same dependency ... that `scribe-client` takes') and lan_dial.rs:31-33 still says 'exactly as the winit client does' - both pre-date the remote-core extraction and the old-client removal (4ddfa49b). lat.md/client.md:4381 documents the link as intentional, but the stated reason (one verifier) is now satisfied by scribe-remote-core. Not tracked in .beads or specs 017/022. The rebuild-amplification magnitude is unmeasured (cargo not run) but the invalidation edge is a Cargo fact.

**Reviewer: corrections**

Feature detail the proposal glosses over: scribe-server enables only remote-core's `tls` feature in [dependencies] (Cargo.toml:299) and `client` only in [dev-dependencies] (349). Putting DeviceIdentity behind `client` would force the server to enable `client` in normal deps, pulling the Observer client code into the server; a dedicated small feature (e.g. identity = ["tls", "dep:rcgen"]) is cleaner. The client currently gets remote-core's `tls` feature only through unification via scribe-server (its own dep at Cargo.toml:37 has no features), so it must enable it explicitly once the edge is removed. scribe-test depends on both crates (scribe-test/Cargo.toml:18, 24), so it still rebuilds on server edits - the saving is the client lib+bin only.

**Reviewer: assessment of the proposal**

Works. Coupling to handle: (1) lan_dial.rs:339-343 has `impl From<identity::IdentityError> for LanDialError`; IdentityError mixes keyring/state-dir variants with Crypto(rcgen::Error), so the moved type needs its own narrow error (from_der only produces Crypto) and the server's IdentityError wraps it. (2) fingerprint_words/hex already live in scribe_remote_core::fingerprint (identity.rs:357-364), so the move has no further server dependencies. (3) macos_proc.rs carries `#[allow(unsafe_code)]` and is listed at tools/lint-suppressions-allowlist.txt:10 - the line must move with the file or `just lint-suppressions` fails; scribe-common already hosts macos_launchd.rs under the same allowlist (line 8). Server callers (child_identity.rs, handoff.rs, ipc_server.rs) keep compiling through a re-export. (4) The singleton.rs:555-562 call site and macos_proc `imp` are cfg(target_os = "macos"): a Linux-only build cannot validate that half, so the macOS CI leg is mandatory. A strictly smaller alternative exists - lan_dial can build CertificateDer/PrivatePkcs8KeyDer directly and derive the id with scribe_remote_core::tls::device_id_from_cert, needing no type move - but it drops from_der's early key validation (failure would surface at handshake instead of at build), so moving the type is the behaviour-preserving choice. Update lat.md/client.md:4381 and the lan_dial.rs module doc.

## client-lib-pub-dead-1: The client lib/bin split hides dead code from rustc: about 47 pub fns have no production caller while the ratchet reports 79/79

- **Lane:** maintainability (dead weight / lib-vs-bin split)
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 3/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- crates/scribe-client/src/lib.rs:61-139 (79 `pub mod`)
- crates/scribe-client/src/main.rs:3-13, 38-127 (11 bin-only mods; `use scribe_client::...`)
- tools/check-reachability.sh:190-258 (module-level 'wired' means a textual `scribe_client::<mod>` mention plus closure)
- `tools/reachability-baseline.txt:28-36`
- `crates/scribe-client/src/workspace_layout.rs:223-231, 612-634 (update_tab_session, is_workspace_empty, next_tab_index, prev_tab_index, reorder_tab)`
- `crates/scribe-client/src/settings/server_action.rs:81-87, 276-284, 335-343 (request_trigger_update, request_lan_env, request_trusted_networks)`
- `crates/scribe-client/src/remote.rs:376-390 (on_severed)`
- `crates/scribe-client/src/tab_bar.rs:33-36, 59-67 (CONTEXT_WARN_THRESHOLD, CONTEXT_DANGER_THRESHOLD, tick_tab_flash)`
- `crates/scribe-common/src/settings_window.rs:17-21 (to_env_value) with crates/scribe-client/src/main.rs:17467`
- `crates/scribe-server/src/agent_api/activity.rs:99-102 (release_caller)`
- `crates/scribe-server/src/session_exit.rs:159-163 (take_reader)`

**Evidence**

The bin is a separate crate from the lib, so every lib item it uses must be `pub`, and rustc never applies dead_code to pub lib items. The project compensates with a perl-in-bash text ratchet whose module section passes (79/79 wired) as soon as a module's name appears in one import.

A token scan of all 2,681 `pub fn`s in crates/ (trailing test modules, tests.rs files and scribe-test excluded) finds 73 whose name occurs exactly once in production code. The heuristic has false positives: one I checked, store::read_envelope, is live. I grep-confirmed the 46 scribe-client candidates as having only in-file test or doc references. An iterated scan adds one more pub fn and three private ones, about 300 lines.

Examples:
- Seven WorkspaceLayout/TabState methods in workspace_layout.rs.
- Three settings request wrappers whose `try_` twins are what settings/window.rs:2984-2985 actually calls. One still documents "the settings webview".
- RemoteConnect::on_severed, superseded by remote.sever at main.rs:21149.
- command_palette set_entries and selected_index; dialog into_parked_paste and into_pending_uri; gpui_image_lifecycle paint_cropped_image; restore_replay next_launch; titlebar pane_title_pill; mouse_state edge_scroll_delta.

The same pattern exists in the other lib crates:
- AgentActivityTracker::release_caller: its doc says disconnect uses it, but only release_all is called, at agent_api/mod.rs:89.
- SessionExitGate::take_reader; lan::discovery is_advertising; SettingsWindowAnchor::to_env_value. Nothing writes SCRIBE_SETTINGS_ANCHOR, yet run_settings still reads it.

Scale, honestly stated: about 3.5% of the client lib's 1,359 pub fns. The surface is mostly live.

**Why it matters**

Unit tests keep dead functions green. Refactors in workspace_layout, remote and settings must keep them compiling and reason about callers that do not exist. Stale docs such as release_caller's describe behaviour the binary does not have.

Because the ratchet's resolution is one import per module, new unreachable functions accumulate without any signal. The 016 reachability audit was run to catch exactly this.

The split also forces the renderer probe and the demo chords into the shipped bin, because terminal and terminal_element are bin-private and unreachable from scribe-test.

**What the auditor ruled out**

- For each cited symbol I grepped crates/ and apps/ including Dart and the frb bridge. layout_available and project_available in remote-core are used by apps/mobile and are excluded.
- I confirmed each cited hit is a definition, a doc comment, or inside a `#[cfg(test)] mod`.
- scribe-test uses only four client lib modules: ci_bar, gpui_image_lifecycle, settings, terminal_image_scene.
- specs/016-gpui-client-rebuild/reachability-audit.md treats unwired surface as a launch-gate defect, so removing it matches stated intent.
- I did not run cargo. The unique-name heuristic misses dead fns with common names, so the true count is likely higher.

**Proposed change**

Step 1 (S, behaviour-preserving): delete the confirmed-dead fns and their tests, or mark them `#[cfg(test)]` where a test uses them as a helper. Fix the release_caller and schedule_persist style docs that describe nonexistent callers.

Step 2 (durable, L, optional): make the bin a thin `fn main() -> ExitCode { scribe_client::app::run() }`. Move main.rs's body to `src/app.rs` and declare the 11 bin modules in lib.rs. Change `pub mod` to `mod` for every module except the four scribe-test imports. rustc's dead_code and `unreachable_pub` then replace the module section of the ratchet.

Ratchet upkeep for step 2: check-reachability.sh and check-parity-inventory.sh:524 read `crates/scribe-client/src/main.rs` by path. Change that one path in each. Keep the `^mod (\w+);` scan pointed at lib.rs. Mechanically rewrite the 241 `main.rs#` anchors in lat.md.

**Pinned by**

`just clippy` and `just test` (deleting an item that has a caller fails to compile); `just reachability` and `just parity-inventory`; `lat check` for the anchors in step 2.

**Enables / depends on**

Step 2 would let the renderer probe move out of the shipped binary into scribe-test and make any TerminalView split land as lib child modules.

**Reviewer: what was re-checked**

tools/check-reachability.sh:180-244 marks a lib module 'wired' when its name appears in any `scribe_client::` path of main.rs or its `mod` submodules, plus transitive closure - purely module-level; tools/reachability-baseline.txt:28-29 shows 79/79. lib.rs has 79 `pub mod`; main.rs:3-13 declares 11 bin-only mods. I re-ran an independent token scan (pub fns whose name occurs exactly once in comment-stripped non-test code across crates/ and apps/): 46 hits in scribe-client, matching the auditor's 46 (also 27 server, 6 remote-core, 5 pty, 5 common, 2 image-decode by this heuristic). Spot-verified by word-grep with zero hits beyond the definition anywhere, tests and scribe-test included: workspace_layout.rs update_tab_session/is_workspace_empty/next_tab_index/prev_tab_index/reorder_tab (224-634), server_action.rs request_trigger_update/request_lan_env/request_trusted_networks (81, 276, 335; other hits are doc comments), remote.rs:378 on_severed, tab_bar.rs:59 tick_tab_flash and both CONTEXT_* consts, mouse_state.rs:111 edge_scroll_delta, gpui_image_lifecycle.rs:453 paint_cropped_image, restore_replay.rs:283 next_launch, titlebar.rs:1196 pane_title_pill, session_exit.rs:161 take_reader, lan/discovery.rs:216 is_advertising, settings_window.rs:19 to_env_value (SCRIBE_SETTINGS_ANCHOR is read at main.rs:17467 and written nowhere in crates/, dist/, tests/, tools/). Test-only: command_palette set_entries/selected_index, dialog into_parked_paste/into_pending_uri, activity.rs:100 release_caller (only its own tests at 296-315; production uses release_all, agent_api/mod.rs:89). scribe-test imports exactly ci_bar, gpui_image_lifecycle, settings, terminal_image_scene.

**Reviewer: corrections**

Of the 46 client candidates, 17 have zero references anywhere and 29 are referenced only from tests. My regex counts 2,437 pub fns in crates/ (auditor: 2,681) - the difference is methodology, the client result is the same. lat.md `main.rs#` anchors: 365 occurrences on 248 lines (223 of them in client.md), not 241. A previous post-cutover dead-code audit exists and is closed: bead scribe-38e.46 (2026-07-29, '67/67 client modules reachable ... both Machete modes clean') - it was module-level, which is exactly the resolution gap described; nothing open tracks fn-level dead code. Extra dead items the auditor did not list: workspace_layout.rs split_workspace_with_id and update_split_direction_for, clipboard.rs:325 is_available.

**Reviewer: assessment of the proposal**

Step 1 is sound and compiler-validated, with three caveats. (a) `lat check` is also a gate: lat.md references pane_title_pill, edge_scroll_delta, paint_cropped_image, split_workspace_with_id and request_trigger_update, so those anchors must be edited in the same change. (b) Several of these are not garbage but evidence of an unwired behaviour (edge_scroll_delta = drag-selection autoscroll; reorder_tab; next_launch); the 016 reachability audit's rule is wire-or-delete, so each needs a one-line decision rather than blanket deletion. (c) Prefer deleting fn + its tests over re-tagging as `#[cfg(test)]`: tagging adds to the 112 cfg(test)-in-production items that are themselves a smell, and for items like dialog into_parked_paste the tests only test the dead fn. Step 2 would genuinely let rustc's dead_code see these (pub items in private modules of a lib are linted), but it is a separate, riskier change: it moves the 25.5k-line highest-churn file, needs path edits in check-reachability.sh (`$gpui/main.rs`, the `^mod (\w+);` scan) and check-parity-inventory.sh:524, 365 lat anchors, and will immediately surface every dead item as a -D warnings failure that must be resolved in the same PR. Treat step 2 as L / medium risk and do not bundle it with step 1. A cheaper durable guard than step 2: add a fn-level section to the existing ratchet using the same once-only token heuristic with a baseline file.

## stale-sunsets-1: Workspace manifest carries gates and comments whose stated sunset has passed

- **Lane:** maintainability (legacy shim with passed sunset / manifest hygiene)
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 2/5, confidence 3/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `Cargo.toml:214-221 (cognitive_complexity = "allow" "while the scribe-client rebuild is in flight")`
- `Cargo.toml:70 (bytes = "1" workspace dependency)`
- `crates/scribe-server/Cargo.toml:285-295 ([package.metadata.cargo-machete] ignored list)`
- `crates/scribe-client/Cargo.toml:38-42 (comment describing the client's dependency as another crate's)`
- `crates/scribe-client/src/lib.rs:55-57 ("The remaining consumers ... land in later beads of the gpui-client-rebuild epic")`
- `crates/scribe-server/src/env_store/delta.rs:132 ("will adopt it once the restore flow lands")`

**Evidence**

- The clippy cognitive_complexity lint is allowed workspace-wide with the condition "disabled while the scribe-client rebuild is in flight ... Re-evaluate ... during the port phases; tracked with the gpui-client-rebuild epic". The rebuild cut over in 3ca897f3 and the old client was removed on 2026-07-28 ("feat: remove retired client and settings delivery"). The re-evaluation never happened, and the lint has been off for the whole period in which main.rs grew from 9.2k to 25.5k lines.
- The server's cargo-machete ignore list dates from the initial commit 111aeec4 and exempts eight crates: rmp-serde, serde, thiserror, uuid, reqwest, semver, serde_json, minisign-verify. All eight are imported directly today (in 10, 16, 10, 3, 3, 1, 5 and 1 non-test files respectively). The list no longer suppresses a false positive; it only prevents the pre-commit machete hook from ever flagging those eight.
- `bytes` is declared in [workspace.dependencies] and used by no member.
- lib.rs's crate doc still describes a spike with consumers to come; all 79 modules are wired.
- compute_against_baseline is `#[cfg(test)]` awaiting a restore flow that shipped in b6b17f7f.

**Why it matters**

Each item is a decision parked on a condition nobody is watching. The lint stays off by default, the machete hook is blind for exactly the heaviest server dependencies, and readers of lib.rs and the manifests are told the client is mid-port. The cost is small per item, but together they make the repo's own gates look stricter than they are.

**What the auditor ruled out**

- The Cargo.toml comment explains why the lint was disabled: feature unification through the tracing macros inflated counts up to 80/15. That cause may still hold, so re-enabling could be noisy. The finding is that the decision is stale, not that the lint must be turned on.
- Grepped each machete-ignored crate in crates/scribe-server/src.
- Grepped `bytes` in all member manifests.
- I could not check whether upstream unix-ancillary has shipped a fixed release (Cargo.toml:245-250); that needs the network. I leave it unjudged.

**Proposed change**

1. Make the cognitive_complexity decision explicit: run clippy once with the lint at warn and record the count. Then either set a calibrated `cognitive-complexity-threshold` in clippy.toml, or rewrite the comment as a permanent rationale without the 'rebuild in flight' condition.
2. Delete the [package.metadata.cargo-machete] ignored list and re-add only entries machete actually misreports.
3. Remove the `bytes` workspace dependency.
4. Rewrite the lib.rs crate doc tail and the client Cargo comment.
5. Delete or wire env_store::delta::compute_against_baseline.

**Pinned by**

`pre-commit run --all-files` (cargo machete, cargo deny, taplo) and `just clippy`.

**Enables / depends on**

A truthful machete gate is the cheap detector for future unused dependencies.

**Reviewer: what was re-checked**

Cargo.toml:213-221: cognitive_complexity = "allow" with the condition 'disabled while the scribe-client rebuild is in flight ... Re-evaluate ... during the port phases; tracked with the gpui-client-rebuild epic'. The cutover (3ca897f3) and old-client removal (4ddfa49b) both landed 2026-07-28; no mention of 'cognitive' anywhere in specs/, lat.md/, docs/, constitution.md or .beads, so the re-evaluation is not tracked. Cargo.toml:70 `bytes = "1"`: no member manifest references it and no `bytes::` use in crates/. crates/scribe-server/Cargo.toml:284-294 machete ignore list of eight crates, present since 111aeec4; all eight are imported directly in crates/scribe-server/src (my file counts: rmp_serde 11, serde 17, thiserror 10, uuid 3, reqwest 3, semver 1, serde_json 8, minisign_verify 1). crates/scribe-client/Cargo.toml:38-42 comment is self-referential. lib.rs:55-57 still says remaining consumers 'land in later beads of the gpui-client-rebuild epic'. delta.rs:131-133: compute_against_baseline is `#[cfg(test)]` 'until the restore flow lands'; the restore path exists (session_manager.rs:2268 read_envelope + render_*_restore).

**Reviewer: corrections**

clippy.toml:1 already sets `cognitive-complexity-threshold = 15`; it is simply inert while the lint is allowed, so proposal item 1's 'set a calibrated threshold in clippy.toml' is really 'change the existing 15, or flip the level'. Bead scribe-38e.46 (closed 2026-07-29) records a post-cutover dependency audit with 'both Machete modes clean' - machete was run then, but with the ignore list in place, so the eight crates were never actually checked. File counts differ slightly from the auditor's (they excluded tests); the conclusion is unchanged. compute_against_baseline is the only reader of StartupBaseline.vars anywhere, so deleting it ties into env-store-forget-1 (the baseline can shrink to a set).

**Reviewer: assessment of the proposal**

All five items are safe, but the bundle is mostly comment/manifest hygiene and sits close to the rubric's anti-finding line; only two items have real leverage. (1) cognitive_complexity: the stated cause (feature unification through tracing macros inflating counts) is structural and has not gone away - the client crate is permanently in the workspace - so flipping to deny will likely produce a large, noisy hit list across server and client; the realistic outcome is a rewritten permanent rationale or a much higher calibrated threshold. This needs one clippy run and a human decision; do not automate the flip. (2) Removing the machete ignore list is validated only by `cargo machete` in pre-commit, not by compiler/clippy/test; it cannot break the build, worst case the hook reports a derive-only false positive and one entry is restored. Items 3-5 (drop `bytes`, rewrite lib.rs doc tail and the client Cargo comment, delete compute_against_baseline with its test at delta.rs:315) are compiler-checked; deleting compute_against_baseline may expose constants used only by it as dead_code under -D warnings, which the compiler will name. Automatable scope: items 2-5 plus comment rewrites; exclude the lint-level change.

## Examined and found sound

- crates/scribe-client/src/terminal_image_renderer_probe.rs (1,093 lines, bin-only): reachable only through the hidden `--terminal-image-renderer-probe` flag (main.rs:17311), used by tests/e2e/visual/terminal-image-renderer.sh and tests/native-macos/terminal-images-metal.sh, documented in lat.md/terminal-images.md:1438. Six commits, inert at runtime. It lives in the shipped bin only because terminal_element is bin-private.
- crates/scribe-server/src/image_sharing_probe.rs (128 lines): a thin facade over the real AttachedSinks used by two scribe-test modules; its doc states no server path calls it. It forces about 15 ipc_server items to be `pub`, but it has two commits and no bug history.
- `--vulkan-probe`: a production feature, run by dist/debian/postinst:690.
- scribe_common::perf_probe plus tools/perf-ab-rig: env-gated by SCRIBE_PERF_PROBE (one atomic load when off), still extended in September (record_render_work). The rig's old-client half now only reads a recorded baseline; not in just or CI. Stale but harmless.
- Non-module `#[cfg(test)]` items in production regions: by my count about 15 in the client and 23 in the server, mostly accessors and constructors (Terminal::feed_output, test_shared_writer, the github_ci counters and new_head field, the TRANSFER_ENV_FAIL_AT fault-injection thread_local in stage_env_rebind). There are zero `cfg(not(test))` or `cfg!(test)` branches in the workspace, so production logic does not fork on test. The one harmful case is forget_session, reported separately.
- Module-level reachability of the client lib: all 79 lib modules have a production import in main.rs or a bin submodule, or are reached transitively (palette via color; pane_tree and workspace_tree via pane_shell). The 79/79 baseline is accurate at module granularity.
- The seven baselined `unhandled-server-message` variants (TrustedDeviceList, TrustedNetworkList, UpdateCheckResult, ReleaseList, EnvPreflightResult, AgentRequestAccepted, AgentResponse): replies to transient settings or CLI connections, handled in settings/server_action.rs. They never arrive on the window stream, so this is a property of the ratchet, not dead protocol.
- tools/gpui-box-drawing-spike, gpui-font-fallback-spike, gpui-window-opacity-spike: 225 lines of Rust plus 17.4k lines of Cargo.lock, standalone `[workspace]` crates pinned to the upstream GPUI rev, referenced only by specs/016 spike notes, no commits since July. Deletable at no cost, but not worth a finding.
- tools/mobile-client-spike (92 files): documented in lat.md/architecture.md:163 as an isolated feasibility probe beside the real apps/mobile; two commits.
- window_state::normalize_legacy_geometry and the 'older server / older client' serde(default) fields: live migrations and compat for users upgrading from the retired client. No stated sunset, small, called at main.rs:1477.
- Dependencies: every dependency in every member manifest is imported by at least one source file. Duplicate version literals (unicode-width in the client, flate2 in scribe-test, futures-util and sha2 in the server, tokio in remote-core) are cosmetic.
- The copy-pasted TestDims / term_with_output fixture across url_detect, vi_mode, split_scroll, smart_selection, selection and search is test-only, despite its [PP] tag in dups.txt.

## Not covered

- I did not run cargo, so nothing here is confirmed by the compiler. The dead-fn list comes from a unique-name token scan plus grep. It undercounts (common method names are invisible to it) and its unverified tail (remote-core, pty, image-decode candidates) may include items used through trait impls or the Flutter bridge.
- Pub structs, enums and consts were scanned the same way (7 candidates, mostly trivial) but not read exhaustively.
- I did not audit whether every scribe-test subcommand is still invoked by an e2e script, nor the internals of the scribe-test probes.
- The third_party/unix-ancillary patch's sunset ("once a fixed release ships on crates.io") needs the network and was not checked.
- The Beads ledger was only grepped through .beads/interactions.jsonl; the issue database itself was not queried, so "not tracked" claims are weak.
- macOS-only and Linux-only dead code behind cfg(target_os) was not examined.
- The rebuild-time cost in the client/server dependency finding is argued from the Cargo dependency edge, not measured.
