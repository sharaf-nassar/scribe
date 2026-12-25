# Audit findings: wire-evolution

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Encoding is NAMED everywhere in production: local IPC (scribe-common/src/framing.rs:60 to_vec_named, u32 length prefix, 64 MiB cap), mobile session profile (scribe-remote-core/src/framing.rs:39), handoff (handoff.rs:493, named since v6, May 2026), crash dump (state_dump.rs:130, AEAD envelope with a version byte), env envelopes. No positional rmp_serde::to_vec in prod. Client persistence is TOML (window_state.rs geometry per window; restore_state.rs index + per-window snapshot); config is one TOML file.

Version gates: REMOTE_PROTOCOL_VERSION=14 exact match for desktop remote links (typed mismatch); local Unix socket has NO version, only per-feature serde-default bools (13 on Hello, 11 on Welcome); handoff declares a content-derived version 6/7/8 inside the payload, checked after full decode; trust stores check `version`; restore-state `version` is write-only.

Ownership: scribe-common/src/protocol.rs types (AiProvider, AiState, ShellTool, WorkspaceTreeNode, CiRunState, SessionPromptState, move/transfer enums) are shared by four boundaries at once: local IPC, remote IPC, HandoffState (and therefore the crash dump), and client restore TOML. Each boundary has its own hand-written downgrade/gate for a new enum value.

Failure policy per boundary: server skips an undecodable client frame; client reader ends the connection on one; handoff decode is all-or-nothing and failure means postinst cold restart (all sessions closed); dump decode failure deletes the dump; restore snapshot parse failure deletes the snapshot; config parse failure is tolerated by the client but fatal to server startup, including the --upgrade receiver.

Tests: IPC golden hex (tests/e2e/fixtures/terminal-images/ipc.json) pins the current encoder; old shapes are hand-mirrored structs. No bytes captured from a released build for handoff.

## server-config-veto-1: A config.toml the new server cannot parse aborts the upgrade receiver before the handoff, then also fails the cold restart

- **Lane:** stability (6 wire/persistence evolution + 5 error design (log-and-continue vs hard-fail on the same file))
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Severity 5/5, Likelihood 3/5, confidence 5/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/main.rs:305 (run_upgrade_receiver: config::load_config()? before receive_handoff)`
- `crates/scribe-server/src/main.rs:182 (run_normal_server: same ?)`
- `crates/scribe-server/src/config.rs:72 (load_config)`
- `crates/scribe-common/src/config.rs:2317 (whole-file toml::from_str, any error is ConfigError)`
- `crates/scribe-client/src/config.rs:233-239 and 256-262 (client: defaults at startup, 'keeping current config' on reload)`
- `crates/scribe-server/src/ipc_server.rs:11629-11638 and 3917-3919 (server reload: warn and keep old config)`
- `dist/debian/postinst:872-884 (watchdog), 1021-1076 (cold-restart branch), 712-740 (cold_restart_server)`

**Evidence**

config.toml is parsed all-or-nothing (one bad value, unknown enum string, or TOML syntax error fails the file). The client's stated policy is 'a broken config never blocks the client' (client config.rs:231) and both client and server live-reload paths keep the previous config with only a warn. Server STARTUP is the one path that hard-fails, and it does so in both entry points. The file has 14 enum-valued key types; one rename already needed an alias (SharingMode 'shared_single_typist', config.rs:2237). No test covers server startup with an unparsable config.

**Why it matters**

1) User saves a typo in ~/.config/scribe/config.toml (or a different build writes an enum value this build lacks; dev and stable share the file per CLAUDE.md). Running client and server silently keep the old config. 2) Next package upgrade: postinst spawns `server --upgrade`; main.rs:305 returns Err before connecting to the handoff socket; the process exits. 3) postinst sees the PID gone, prints 'Hot-reload failed ... will CLOSE all open terminal sessions', and (immediately when there is no tty) runs cold_restart_server, which pkills the healthy old server. 4) systemctl start runs run_normal_server, which fails on the same parse error: 'Scribe server restart failed'. Result: every PTY session lost and no server, with the cause only in a log. On macOS the launchd path reaches the same run_normal_server failure under KeepAlive.

**What the auditor ruled out**

Read main.rs main()/run_launchd_managed for a higher-level fallback: none, the error propagates to process exit. Checked that unknown keys are ignored (no deny_unknown_fields) so only invalid values/syntax trigger it. grep of specs/017 spec.md, lat.md/server.md, common.md, settings.md and .beads/interactions.jsonl found no mention of server startup on a bad config; the `?` dates from the initial commit (111aeec4), so it looks unexamined rather than chosen.

**Proposed change**

Add `scribe_server::config::load_startup_config() -> (ScribeConfig, Option<ScribeError>)` and use it at main.rs:182 and :305. On parse failure it logs at error level and returns a fail-closed fallback (`ScribeConfig::default()` with remote/LAN listeners off and agent_api policy at its most restrictive mode), so the handoff proceeds and sessions survive. Keep the error in server state so the first Welcome/status line can tell the user the config was not applied. Step order: (1) helper + unit test, (2) switch the two call sites, (3) surface the error.

**Pinned by**

New unit test for load_startup_config with a broken file under a temp XDG_CONFIG_HOME; new e2e variant of tests/e2e/func/hot-reload.sh that corrupts config.toml before `scribe-test server upgrade` and asserts the pre-upgrade session still answers.

**Enables / depends on**

Makes the handoff independent of user-editable state; prerequisite for trusting handoff-golden-1's guarantee end to end.

**Reviewer: what was re-checked**

Re-read crates/scribe-server/src/main.rs:182 and :305: both entry points do `config::load_config()?`, and :305 runs before `handoff::receive_handoff()` at :316, so a parse error exits the upgrade receiver before it ever dials the handoff socket. main() (main.rs:131-148) has no fallback; the error is the process result. scribe-common/src/config.rs:2317-2318 is a whole-file `toml::from_str` mapped to ConfigError. Client tolerance confirmed at scribe-client/src/config.rs:233-238 (defaults) and :256-261 (keep current); server reload tolerance confirmed at ipc_server.rs:11629-11638 (warn + return) and :3917-3919 (listeners left unchanged). postinst:872-881 returns 1 when the upgrade PID dies, and :1021-1076 then goes to cold_restart_server (:712-740), which pkills the old server. Extra evidence the hard-fail is unexamined rather than chosen: main.rs:671-680 `load_env_persistence_seed` already tolerates a config load failure at startup, a branch that is unreachable today because :182 has already aborted. Nothing in specs/017, lat.md/server.md, common.md, settings.md or .beads/interactions.jsonl covers server startup on a bad config. No `deny_unknown_fields` in config.rs, so only invalid values or syntax trigger it. I did not run anything; this is from reading.

**Reviewer: corrections**

(1) dist/scribe-server.service is Type=simple with Restart=on-failure, RestartSec=1. `systemctl --user start` returns 0 as soon as the process is exec'd, so cold_restart_server most likely returns 0 and postinst prints 'Scribe server restarted with new version' while the unit crash-loops on the same parse error. The 'Scribe server restart failed' line the auditor quotes is the less likely outcome; the real one is arguably worse (false success). (2) The cold restart is not always immediate: postinst:1041-1049 defers it behind the in-app update prompt when DEFER_COLD_RESTART_FLAG exists, and :1053-1056 waits for Enter when a tty is readable. The user is warned but has no way to avoid the session loss short of fixing the file. (3) On macOS, run_launchd_managed (main.rs:264-280) turns the failed receiver into 'warm handoff refused' with exit Ok while the predecessor serves; the run_normal_server failure under KeepAlive only comes after the user approves the cold restart.

**Reviewer: assessment of the proposal**

Sound and small, but `ScribeConfig::default()` is not uniformly fail-closed and the auditor only names remote and agent_api (both already off/Deny by default: config.rs:2207-2217, 2077-2092). Fields that need a decision: clipboard_policy defaults to write_mode Allow / read_mode Prompt (config.rs:1047-1055), so a user who set deny would be loosened; images_enabled defaults true; update defaults enabled. Hidden coupling on the upgrade path: `scrollback` from the fallback config (10_000) is passed to SessionManager::restore_from_handoff (main.rs:327-330), and apply_handoff_content clamps restored history with `min(scrollback_rows, scrollback)` (session_manager.rs:~796-800), so a user configured for 100k lines would have restored scrollback truncated on a fallback handoff; the fallback should use MAX_SCROLLBACK_LINES for the restore, not the default. workspace_roots would be empty until the next good reload. The later reload path (ipc_server.rs:11629) keeps whatever is in memory when the file is still broken, so the fallback persists silently unless the error is surfaced; step 3 is not optional. With those handled the change is worth doing; the choice of fallback policy needs a human decision.

## client-reader-fatal-decode-1: Client reader ends the connection on one undecodable frame; the server-side fix for the same bug class was never mirrored

- **Lane:** stability (6 wire evolution (old window vs new server on the unversioned local socket))
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 3/5, confidence 5/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/main.rs:19871-19873 (run_reader: read_message(...).map_err(to_string)?)`
- `crates/scribe-client/src/main.rs:17762-17811 (supervise_connection: redial loop, delay reset to 100 ms after any live connection)`
- `crates/scribe-common/src/framing.rs:26-29 (doc: Deserialization error is recoverable, frame fully consumed)`
- `crates/scribe-server/src/ipc_server.rs:6370-6375 and 5076-5081 (server skips undecodable frames)`
- `crates/scribe-common/src/protocol.rs:213-232 (LegacyLogin shim and its comment)`
- `lat.md/protocol.md:764`

**Evidence**

Commit b8467a5c (Aug 1, 'fix: skip undecodable IPC message frames') made the server continue after a frame-aligned decode error; the client was not changed. The consequence is documented in the code itself: LegacyLogin (commit b3cff891) exists because 'a client's reader ends the connection on a frame it cannot decode, so such a window would reconnect, be sent the same roster, and reconnect again without end', observed on the dev install per lat.md/protocol.md:764. Every later capability bit (lan_approval_dismiss in 117b0716, ai_background_wait, ci_run_bar) is justified by the same 'older window cannot decode' sentence.

**Why it matters**

A client window outlives a server upgrade (postinst relaunches clients only when its checks pass; macOS and dev flows do not). Any frame the old build cannot decode (ungated new ServerMessage variant, new value in a nested enum, a field that became absent) makes run_reader return Err. supervise_connection redials after 100 ms; because the connection was live the backoff resets each time. If the frame is part of attach state (SessionList, ShareRoster, CI replay) the window loops forever, re-attaching and replaying every session each cycle. The only defence today is that every author remembers a capability gate at every send site.

**What the auditor ruled out**

Looked for an intentional fail-closed rationale: lat.md/server.md:25 documents skip-on-decode-error for the server only; nothing documents the client choice. Confirmed read_message returns ScribeError::Deserialization only after the whole payload is consumed (framing.rs:43-46), so skipping keeps alignment. Remote links are exact-version so skipping there changes nothing in practice.

**Proposed change**

In run_reader match the read result: on `Err(ScribeError::Deserialization { source })` log, bump a counter next to UNHANDLED_SERVER_MESSAGES (main.rs:18990), set a one-line status ('server sent a frame this build cannot read; restart this window to update') and `continue`; keep Io and oversize errors fatal. This is the same split the server made in b8467a5c. It only protects builds from now on, which is exactly the long-term case.

**Pinned by**

New client test beside the existing serve_connection tests (main.rs:22227 area): write a frame with an unknown `type` tag followed by a valid frame and assert the second is dispatched and the connection stays up.

**Enables / depends on**

Lets future additive variants degrade to a dropped frame instead of a reconnect loop; reduces the blast radius of every miss in enum-evolution-fanout-1.

**Reviewer: what was re-checked**

Re-read scribe-client/src/main.rs:19871-19873: `read_message(&mut reader).await.map_err(|error| error.to_string())?` makes every error, including a frame-aligned Deserialization, end run_reader. supervise_connection (main.rs:17762-17811) redials; `connection_ended` resets the delay to INITIAL_RECONNECT_DELAY = 100 ms (main.rs:17737) after any live connection, so the loop does not back off. framing.rs:26-29 documents Deserialization as recoverable with the payload fully consumed (code at :43-46 confirms read_exact precedes decode). Server skips at ipc_server.rs:5076-5081 and :6370-6375. Commit b8467a5c touched framing.rs, ipc_server.rs and two lat.md files only; no client file. protocol.rs:213-219 and lat.md/protocol.md:764 state the client behavior and the resulting reconnect loop in the project's own words, and LegacyLogin exists solely to work around it. lat.md/server.md:25 documents the skip for the server only; no document states the client's fatal handling as intended. Not tracked in .beads or specs/017.

**Reviewer: corrections**

run_reader is shared by local and remote links (ctx.is_remote), so the change touches both unless scoped. I did not verify the auditor's claim that reusable reader tests exist near main.rs:22227; run_reader has one production caller (main.rs:18123) and takes a ReaderCtx, so the proposed test may need a small extraction first.

**Reviewer: assessment of the proposal**

Would work; same split the server already made. Caveats: (a) skipping changes the failure from a visible reconnect loop to a connected window missing state. If the dropped frame is SessionList or a reply to a pending request, the window stays up but empty or waiting, so the status line is required, not optional. (b) Consider keeping the remote link fatal (`if ctx.is_remote` keep current behavior), since that link is exact-version and an undecodable frame there is a real protocol fault. (c) It only helps builds from now on; LegacyLogin and existing capability gates must stay. A cheaper test shape: factor the read into a small function returning Frame / Skipped / Fatal and unit-test it on a byte buffer with an unknown `type` tag followed by a valid frame.

## handoff-golden-1: Handoff decode is all-or-nothing over shared wire types, so best-effort state can veto the session transfer, and no released payload is pinned

- **Lane:** stability (6 wire evolution (old server to new server on the Debian upgrade path))
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Severity 5/5, Likelihood 2/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/handoff.rs:178-198 (HandoffState: ci_windows, transfer_ledger beside sessions)`
- `crates/scribe-server/src/handoff.rs:201-292 (HandoffSession)`
- `crates/scribe-server/src/handoff.rs:122-148 (handoff_state_version, handoff_version_accepted)`
- `crates/scribe-server/src/handoff.rs:854-868 and 936-947 (decode first, version gate after)`
- `crates/scribe-server/src/workspace_transfer.rs:52-66 (untagged TransferLedgerEntry)`
- `crates/scribe-server/src/github_ci.rs:766-777 (HandoffCiWindow.last_state: CiRunState)`
- `crates/scribe-server/src/handoff_tests.rs:619-647 and 674-701 (PriorHandoffSession nests current types)`
- `dist/debian/postinst:1021-1058`

**Evidence**

handoff.rs has 19 commits and 9 fix commits since July; protocol.rs, whose types it embeds, has 62. Past incident: commit 536890e0 (May) records that positional encoding 'silently broke previous-version hot-reloads' and sessions were lost. The fix moved to named maps but added no cross-version fixture. Today one rmp_serde::from_slice (handoff.rs:946) decodes sessions together with a 64-entry idempotency ledger (an untagged enum over WorkspaceMoveRefusal/WorkspaceMoveOperation, both extended in Aug and Oct), CI poll state and prompt history, all of which the struct's own comments call recoverable if absent. The 'prior version' tests build PriorHandoffSession from the CURRENT ScreenSnapshot, SessionContext, AiProcessState, HandoffWorkspace and HandoffWindowState, so they pin only the top-level field list. The only e2e (tests/e2e/func/hot-reload.sh) hands off between two copies of the same binary. I compared HandoffCiWindow and CiRunState at tags v0.1.10, v0.1.15, v0.2.1, v0.2.4, v0.3.0 against HEAD: additions were all serde-default, so the discipline has held by hand so far.

**Why it matters**

Any future edit to a type in the HandoffState closure that an old sender's bytes cannot satisfy (a required field added to CiRunState, a renamed refusal variant, a restructured ledger entry) fails the whole decode. receive_handoff returns Err before ACK, postinst reports 'Hot-reload failed' and cold-restarts: every terminal session closes for every upgrading user. Nothing in CI would notice, because no test decodes bytes produced by a released build. Secondary wart: acceptance is `supported, supported-1, or 6 when supported is HANDOFF_VERSION`, a special case that must be rewritten by hand at the next bump or image-bearing v7 senders get refused.

**What the auditor ruled out**

Read the HANDOFF_VERSION comment block and module docs for intent: they describe the additive-default convention but no enforcement. Checked that new-to-old skew fails safe (decode error or version gate, no ACK), so the risk is confined to old-to-new. Checked scribe-test/src/ipc_fixtures.rs:84-107: golden hex exists for IPC frames only and is required to equal the current encoder. specs/017 treats handoff compatibility as a constraint ('all wire/handoff changes additive'), not as something tested.

**Proposed change**

(1) Golden corpus: add `scribe-test handoff-fixture --dump` (mirroring ipc_fixtures::verify's dump mode) that writes a representative named-msgpack HandoffState with every optional populated; commit one file per release tag under crates/scribe-server/tests/fixtures/handoff/, and a test `released_handoff_payloads_still_decode` that decodes each into the current HandoffState and passes handoff_version_accepted. (2) Two-tier decode in a new `HandoffState::decode(bytes)`: try the full struct; on error decode `HandoffCore` (version, sessions with id/workspace/pid/identity/size/replay/title/shell/cwd/env ids, workspaces, trees, windows) and fill ai_state, prompt_state, context, ci_windows, transfer_ledger with defaults, logging the strict error. (3) Replace the acceptance special case with `HANDOFF_MIN_ACCEPTED..=HANDOFF_VERSION`.

**Pinned by**

Existing: handoff_tests.rs prior_version_payload_decodes_with_absent_child_identity, pi_provider_state_requires_v8_and_preserves_safe_handoff_directions; scribe-test terminal_image_handoff compatibility evidence. New: the released-payload corpus test and a test that a payload with an undecodable ledger entry still restores its sessions.

**Enables / depends on**

state-dump-projection-1 can reuse HandoffCore; makes protocol.rs refactors safe to attempt.

**Reviewer: what was re-checked**

Re-read handoff.rs:178-198 (HandoffState with ci_windows and transfer_ledger beside sessions, both serde(default)), :201-292 (HandoffSession), :122-148 (version helpers), :854-868 (read_state then version gate) and :936-947 (single `rmp_serde::from_slice` over the whole struct). workspace_transfer.rs:52-66 is an untagged enum over transfer/move results; github_ci.rs:766-777 embeds CiRunState. handoff_tests.rs:619-647 PriorHandoffSession nests current ScreenSnapshot, SessionContext, AiProcessState, HandoffWorkspace and HandoffWindowState, so it pins only the absent-key case at the top level. Commit 536890e0 confirms the past incident in its own message ('Positional encoding silently broke previous-version hot-reloads'). No handoff byte fixture exists: crates/scribe-server/tests/fixtures holds shell stubs only, tests/e2e/fixtures has no handoff payload, and scribe-test ipc_fixtures.rs:84-107 covers IPC frames against the current encoder. specs/017 spec.md:374-375 and :425 state additive handoff changes as a constraint, not a test. Not tracked in .beads. The acceptance special case is as described: with supported = 9 the predicate would accept 9, 8 and 6 and refuse 7.

**Reviewer: corrections**

prior_version_payload_decodes_with_absent_child_identity encodes `version: 5` and only checks decode; it never calls handoff_version_accepted, so it does not exercise the gate at all. I did not re-diff the nested types at the five tags the auditor lists; tags through v0.3.4 exist. `handoff_version_accepted(version, supported)` is called with supported = 6 and 7 to simulate old receivers (handoff_tests.rs:843-844, scribe-test terminal_image_handoff.rs:638-652) and by state_dump.rs:246, so replacing it with a constant range must keep a form those callers can use.

**Reviewer: assessment of the proposal**

Part 1 (golden corpus) has most of the payoff and is low risk, with one practical limit: payloads for already-released tags cannot be produced by a HEAD binary. They need a one-off build of each old tag or hand-written Prior structs, so realistically the corpus pins from the current release forward and should be dumped by the release script. Part 3 is trivial; today 6..=8 equals the accepted set. Part 2 (two-tier decode) is the risky piece: it turns a loud failure into silent loss of ai_state, prompt history and image state with only a log line, which sits awkwardly with the documented rule that image state must not be silently discarded (handoff.rs:278-283, written for rollback); and HandoffCore still embeds protocol.rs types (WorkspaceTreeNode, HandoffWindowState, SessionReplay), so it only protects against skew in the best-effort fields. The fd count is tied to sessions.len() (handoff.rs receive path), so the core tier must never drop a session. Recommend landing 1 and 3 first and treating 2 as a separate decision.

## enum-evolution-fanout-1: One new value on a shared protocol enum needs a hand-written downgrade on four boundaries; capability bools are stored five ways and never retire

- **Lane:** maintainability (1 change amplification / duplicated source of truth, 6 migration code that never dies)
- **Reviewer verdict:** Partially confirmed; value 3/5; effort L; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 4/5, confidence 4/5; effort L; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-common/src/protocol.rs:1100-1162 (Hello: 13 serde-default fields)`
- `crates/scribe-common/src/protocol.rs:1633-1694 (Welcome: 11)`
- crates/scribe-common/src/protocol.rs:2560-2613 (make_pi_provider_compatible / make_background_wait_compatible with `_ =>` arms)
- `crates/scribe-server/src/ipc_server.rs:2263-2274 (five atomics on OutputQueueShared)`
- `crates/scribe-server/src/ipc_server.rs:2426-2459 (compatible_message)`
- `crates/scribe-server/src/ipc_server.rs:4907-4939 and 5613-5640 (claim_hello_window destructure, HelloClaim)`
- `crates/scribe-client/src/main.rs:18059-18096 (Hello literal)`
- `crates/scribe-server/src/handoff.rs:122-135 (version predicate lists Pi and images only)`
- `crates/scribe-client/src/restore_replay.rs:719-732 (legacy_persisted_kind)`
- `crates/scribe-remote-core/src/project.rs:27-39 (RunState with #[serde(other)] Unknown)`

**Evidence**

Adding AiProvider::Pi (459a4f00) touched 13 files / 550 lines: a Hello bit, a Welcome bit, two downgrade functions, REMOTE_PROTOCOL_VERSION, HANDOFF_VERSION 8 plus a content predicate, and a restore-snapshot downgrade. Adding AiState::WaitingForBackground (8b6eb595, 25 files) missed the agent-API path and needed f465d6d0 a month later; it was also never added to handoff_state_version (harmless only because the decode fails safe). The single bool lan_approval_dismiss (117b0716) appears 31 times in 12 files. Co-change since mid-Aug: protocol.rs with ipc_server.rs 25, main.rs 22, scribe-test daemon.rs 17, ipc_fixtures.rs 10; the ipc.json golden was regenerated 11 times. Capabilities live in five places (queue atomics, a packed image word, HelloClaim fields, typed participant capabilities, a CI subscriber), and the downgrade matches end in wildcards, so a new variant carrying AiState compiles without a decision. LegacyLogin's stated removal condition ('once no client older than protocol 14 can still be running') cannot be observed because the local Hello carries no build generation.

**Why it matters**

Every new server-to-client variant or enum value costs the same checklist, part of it unenforced: Hello field, Welcome field, the four struct literals in scribe-test (daemon.rs:419 and 594, workspace_transfer.rs:99, ipc_fixtures.rs:228), claim_hello_window, a storage slot, a gate at each send site, the IPC downgrade, the agent path, the handoff predicate, the restore shim, a fixture re-dump and lat.md. A missed item is a decode failure in an older peer (see client-reader-fatal-decode-1). The count of bits only grows: 9 added in five months.

**What the auditor ruled out**

lat.md/protocol.md:58-66, 189, 714-716 document capability-bit negotiation as the intended local policy and exact-match as the remote policy; I am not proposing to change either, only where the decision lives. Checked that OutputSink::enqueue (ipc_server.rs:2479) is a single choke point for queued frames, so a central gate is feasible. Checked tools/check-parity-inventory.sh:186-193: its variant regex accepts `Name(`, so a newtype variant keeps the ratchet working. The newer crate already uses the tolerant-reader pattern with a test stating why (project.rs:217-226).

**Proposed change**

Step 1 (byte-identical): turn the payloads into `pub struct Hello` / `pub struct Welcome` with `#[derive(Default)]`, variants `Hello(Hello)` / `Welcome(Welcome)`; internally tagged newtype variants encode the same map, and ipc.json's local_hello_new / local_welcome_new hex proves it. Test literals become `Hello { ci_run_bar: true, ..Default::default() }`. Step 2: `Hello::capabilities() -> LocalCapabilities` (one bitset) stored once on the connection, replacing the five atomics and six HelloClaim fields. Step 3: `ServerMessage::for_peer(&self, caps) -> Option<Cow<Self>>` in protocol.rs with an EXHAUSTIVE match (no wildcard) called from enqueue; site checks stay as optimisations; the agent path and handoff predicate call the same per-enum helpers. Step 4 (policy change, needs sign-off): give leaf unit enums an `#[serde(other)] Unknown` as project.rs does, and add a serde-default `generation: u32` to Hello/Welcome so old bits and shims get a measurable sunset.

**Pinned by**

scribe-test ipc_fixtures verify against tests/e2e/fixtures/terminal-images/ipc.json (byte equality for steps 1-2); protocol.rs negotiation tests at 3079-3410; ipc_server tests session_observer.rs (capability gate) and the Pi/background-wait compatibility tests cited at lat.md/test.md:2313-2319.

**Enables / depends on**

Steps 1-3 are behavior-preserving and can land alone. Step 4 is what stops the bit count growing and lets LegacyLogin, legacy_persisted_kind and the Pi/background downgrades be deleted on evidence.

**Reviewer: what was re-checked**

Facts mostly hold. protocol.rs:1100-1162 Hello has 13 serde(default) fields; make_pi_provider_compatible and make_background_wait_compatible (protocol.rs:2576-2613) end in `_ => true` / `_ => {}`; ipc_server.rs:2263-2274 has binary_output, image_capabilities, pi_provider, ai_background_wait, lan_approval_dismiss atomics; compatible_message at :2426-2459 and enqueue at :2479 is the single choke point; claim_hello_window destructures 14 fields at :4907-4922; four non-legacy Hello literals in scribe-test (daemon.rs:419, :594, workspace_transfer.rs:99, ipc_fixtures.rs:228). Commit stats match (459a4f00: 13 files / 550 insertions; 8b6eb595: 25 files). But the fan-out itself is the documented local policy: lat.md/protocol.md:58-62 calls capability bits 'the existing capability-bit compatibility pattern', and HelloClaim (ipc_server.rs:5613-5640) carries deliberate typed wrappers (AgentApiCapability, WorkspaceTransferCapability, WorkspaceMoveCapability, TabTransferCapability). So 'stored five ways' is partly typed-by-design, and the real defect is narrower: wildcard arms in the downgrade functions and no single place that forces a decision per variant.

**Reviewer: corrections**

Welcome (protocol.rs:1633-1694) has 12 serde(default) fields, not 11. f465d6d0 landed 50 minutes after 8b6eb595 on the same day (2026-09-24 19:13 and 20:03), not a month later; it is evidence of a miss within the same work session, which is weaker than claimed. 'lan_approval_dismiss appears 31 times in 12 files' is repo-wide including lat.md and specs; in Rust sources it is 27 occurrences in 8 files. '9 bits added in five months' not re-verified.

**Reviewer: assessment of the proposal**

Step 1 works and is byte-provable: internal tagging supports a newtype variant wrapping a struct (the warning at protocol.rs:2718-2721 concerns a newtype wrapping a String), tools/check-parity-inventory.sh:186-193 accepts `Name(`, and ipc.json has local_hello_new / local_welcome_new to pin bytes. Step 3 as written collides with the lint gate: ServerMessage has roughly 90 variants, and an exhaustive no-wildcard match exceeds clippy's too-many-lines threshold of 80 (clippy.toml:3, deny), so it needs a suppression (which the lint-suppressions ratchet counts) or a split into grouped helpers that loses single-match exhaustiveness. Step 2 cannot be a Hello-derived immutable bitset: the image word also carries IMAGE_RUNTIME_ENABLED_BIT (ipc_server.rs:2276-2278), which changes at runtime with the master switch, and it would discard the typed capability wrappers. Step 4 changes wire policy and adds an Unknown variant that fans out to every exhaustive match on AiProvider/AiState; the auditor correctly flags it as needing sign-off. Smaller change with most of the payoff: step 1 alone, plus replacing the two wildcard arms with a per-variant classification kept under the line limit (for example a `carries_ai_metadata()` helper matched exhaustively in groups).

## restore-state-unversioned-1: Restore snapshots carry a version nobody reads, are deleted when they fail to parse, and an unparsable index disables restore for good

- **Lane:** stability (6 persistence evolution (client TOML state))
- **Reviewer verdict:** Partially confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 2/5, confidence 4/5; effort M; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/restore_state.rs:28-31 and 66-68 (version fields)`
- `crates/scribe-client/src/restore_state.rs:373-376 (load_window: read_toml(...).ok())`
- `crates/scribe-client/src/restore_state.rs:391-432 (claim_first_window: None arm calls remove_window)`
- `crates/scribe-client/src/restore_state.rs:480-500 (read_index_for_update: parse error is returned, never repaired)`
- `crates/scribe-client/src/main.rs:7349-7351 (upsert_index failure only logged)`
- `crates/scribe-client/src/restore_replay.rs:719-732 (legacy_persisted_kind)`
- `crates/scribe-client/src/window_state.rs:736-745 (non-atomic std::fs::write)`
- `crates/scribe-server/src/lan/trust.rs:196-200 (contrast: version is checked)`

**Evidence**

`version: 1` is written at 8 literal sites and compared nowhere (grep for any read of the field found none). The snapshot embeds shared protocol enums (AiProvider, AiResumeMode, ShellTool, LayoutDirection, flattened SessionPromptState); protocol.rs comments at 327-328 and 349-350 warn that these 'are also persisted in client restore-state TOML'. legacy_persisted_kind exists only because an older build cannot read `provider = "pi"`. load_window maps missing file and parse failure to the same None, and the None arm deletes the file ('File missing or corrupted — clean up'). The index has the opposite failure mode: a parse error makes upsert_index, remove_from_index and claim_first_window all return early forever. Separately, 49cd57d6 (Sept) made config, profiles and restore snapshots atomic but left window_state.rs:742, which stores geometry, zoom and pinned boards.

**Why it matters**

Deletion: a snapshot written by a build that knows an enum value or required field this build does not (rollback after an update, or dev and stable sharing the state dir) fails toml::from_str; the next cold start removes the user's only layout record instead of leaving it for a build that can read it. Stuck index: one unparsable index.toml silently turns off cold-restart restore for every window until the user deletes the file by hand. Geometry: a crash during std::fs::write leaves a truncated file that parses as nothing, so the window reopens at defaults without its board pins.

**What the auditor ruled out**

env_store/gc.rs:17-21 states the design: 'The client drops unreadable snapshots on its next cold start, so that state resolves itself', so deletion of CORRUPT files is intended. What is not addressed anywhere (lat.md/client.md cold-restart section, restore_state tests) is version skew, and the store has a version field apparently meant for it. Snapshot writes are atomic and fsynced (restore_state.rs:248-262), so truncation is not the trigger; skew is.

**Proposed change**

In restore_state.rs: add `const RESTORE_STATE_VERSION: u32 = 1` used by all writers; make load_window return `Result<WindowRestoreState, LoadError { Missing, Newer(u32), Unreadable }>` by first parsing a `VersionProbe { version }` projection. claim_first_window deletes only on Missing; for Newer/Unreadable it renames the file to `<id>.toml.unreadable` and drops the index entry. In read_index_for_update, on parse error rename index.toml aside and rebuild the index from the files in windows/. Route window_state.rs:742 through the existing write_private_temp_file + rename helper.

**Pinned by**

Existing restore_state tests claim_first_window_skips_non_replayable_and_reports_remaining, stale_claim_becomes_claimable_again, missing_claim_stamp_restarts_its_ttl; window_state legacy-geometry tests at 870-901. New: a snapshot with an unknown `kind` survives a claim scan; a garbage index.toml is rebuilt.

**Enables / depends on**

With a checked version, legacy_persisted_kind and its promote counterpart get a removal condition.

**Reviewer: what was re-checked**

Code claims hold. `version: u32` at restore_state.rs:30 and :67 is written as the literal 1 at 8 sites (restore_state.rs:492, :626, :798; restore_replay.rs:177, :763, :832; main.rs:24668; pane_shell.rs:2120) and no read of the field exists in scribe-client. load_window collapses missing and unparsable into None; claim_first_window's None arm (restore_state.rs:421-426) calls remove_window. read_index_for_update (:480-500) returns the parse error with no repair. window_state.rs:736-745 saves with a plain `std::fs::write`; commit 49cd57d6 did not touch window_state.rs. However, deleting unreadable snapshots is documented intent, not an oversight: the claim_first_window doc says 'Corrupted entries are skipped and removed', and env_store/gc.rs:19-22 relies on it ('The client drops unreadable snapshots on its next cold start, so that state resolves itself'). The project handles forward skew on the writer side (legacy_persisted_kind, restore_replay.rs:719-732). The stuck-index scenario has no realistic trigger: save_index goes through write_toml_atomic (restore_state.rs:314-316) and the index schema is five scalar/list fields with the newer two defaulted.

**Reviewer: corrections**

Most of the 8 `version: 1` sites appear to be test fixtures; the production writers I confirmed are restore_state.rs:492 and restore_replay.rs:177. The stuck index should be rated as theoretical. The window_state non-atomic write is the one part with a plain crash trigger.

**Reviewer: assessment of the proposal**

Three unrelated changes bundled. (a) Routing window_state.rs:742 through temp file + rename is small, safe and worth doing alone. (b) Not deleting on parse failure is reasonable, but the `.unreadable` quarantine has costs the proposal omits: LaunchRecord carries prompt history, nothing would ever read or expire the quarantined file, and gc.rs builds its reference set from windows/*.toml, so the env envelopes that file names get swept after the retention window anyway. Leaving the file in place under its .toml name instead would break gc's stated assumption that unreadable snapshots resolve themselves. (c) The VersionProbe is speculative while every writer emits 1; it buys nothing until someone bumps it. (d) Index rebuild from windows/ would resurrect claimed or intentionally forgotten windows unless it is careful. Suggested scope: do (a); for (b) distinguish NotFound from parse error and log the parse error with the path before removal, or quarantine with an age-based cleanup.

## handoff-v4-snapshot-dead-1: The v4 handoff snapshot fallback is unreachable but still takes a registry write lock on every attach replay

- **Lane:** maintainability (9 dead weight (compat shim whose sunset has passed))
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 3/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/handoff.rs:222-228 (HandoffSession.snapshot)`
- `crates/scribe-server/src/session_manager.rs:765-790 (apply_handoff_content fallback)`
- `crates/scribe-server/src/ipc_server.rs:1709-1711, 1836, 1841-1843 (LiveSession.handoff_snapshot, has_handoff_snapshot, take_handoff_snapshot)`
- `crates/scribe-server/src/ipc_server.rs:15185 (the only producer writes snapshot: None)`
- `crates/scribe-server/src/attach_flow.rs:285-286 (resize skipped when has_handoff_snapshot)`
- `crates/scribe-server/src/attach_flow.rs:366-377 (take_session_replay: live_sessions.write() to take it)`
- `crates/scribe-server/src/handoff_tests.rs:427-470 (v4_legacy_handoff_snapshot_is_restored_durably)`

**Evidence**

Every production constructor of HandoffSession sets `snapshot: None` (ipc_server.rs:15185, session_manager.rs:1476, state_dump.rs:365; no assignment to the field exists outside tests, and the same was true at tag v0.1.10). Payloads below v6 are refused by handoff_version_accepted (accepted set is 6, 7, 8) and predate named encoding, so a populated `snapshot` cannot arrive. The plumbing still has 21 production references across four files in the two hottest server files. take_session_replay's doc says 'the common v5 case does not need to touch the registry at all', but lines 373-377 take the LiveSessionRegistry write lock unconditionally, per session, on every attach.

**Why it matters**

Each change to attach ordering or resize-before-replay has to reason about a branch (`!entry.has_handoff_snapshot`) that cannot be true, and the test suite keeps that branch alive by constructing a state no sender can produce. The write lock serialises attach replays against every reader of the session registry for no benefit, on the reconnect path that runs after each upgrade.

**What the auditor ruled out**

Checked whether the fallback covers replay decompression failure: it returns handoff_session.snapshot, which is None for every reachable sender, so the outcome is the blank session either way. Checked wire safety of removal: the field is Option without skip, serde treats a missing Option as None, so v6-v8 receivers still decode a payload without the key and current receivers ignore the key from old senders. lat.md/server.md:255 and :996 describe the v4 path as preserved history, not as a requirement.

**Proposed change**

Delete HandoffSession.snapshot, LiveSession.handoff_snapshot, has_handoff_snapshot, take_handoff_snapshot and the legacy drain in take_session_replay (which then needs no registry access); make apply_handoff_content return () and log on decompress failure. Remove make_v5_state's legacy half and the v4 test; update lat.md/server.md:255.

**Pinned by**

handoff_tests.rs restore_from_handoff_v5_replay_populates_term_durably, restore_from_handoff_v5_restored_term_survives_multiple_snapshots, undecodable_recovered_replay_leaves_the_session_blank; e2e func/hot-reload.sh and handoff-truecolor.sh.

**Enables / depends on**

Shrinks the HandoffState type closure (drops ScreenSnapshot) ahead of handoff-golden-1.

**Reviewer: what was re-checked**

Re-read every reference. The only production constructor, LiveSession::stage_for_handoff (ipc_server.rs:15175-15185), writes `snapshot: None`; at the commit that introduced v6 (536890e0, ipc_server.rs:2924 at that rev) the sender already wrote None, so no v6-v8 sender has ever populated it. handoff_version_accepted (handoff.rs:144-148) admits only 6, 7 and 8 for the current receiver, and state_dump.rs:246 applies the same gate, so a populated snapshot cannot arrive from either source. apply_handoff_content (session_manager.rs:773-790) returns `handoff_session.snapshot.clone()` on both fallbacks, which is None for every reachable payload, so LiveSession.handoff_snapshot (ipc_server.rs:1711) is always None, has_handoff_snapshot (:1836) always false, and the guard at attach_flow.rs:285-286 always passes. take_session_replay (attach_flow.rs:372-377) still takes `live_sessions.write().await` unconditionally per session, contradicting its own doc comment above. Not tracked in .beads or specs/022.

**Reviewer: corrections**

The write-lock cost is real but small (one short tokio RwLock write per session per attach); the main value is removing an unreachable branch from attach ordering, not performance. lat.md/server.md (~line 254) describes the v4 resize skip as current behavior rather than history, so it must be rewritten, and the v4 test carries a lat anchor that `lat check` will validate.

**Reviewer: assessment of the proposal**

Works. Wire safety checked: `snapshot` is `Option<ScreenSnapshot>` with no serde attribute, and serde's derive fills a missing Option with None, so older receivers decode a payload without the key and the current receiver ignores the key from older senders (no deny_unknown_fields). The decompress-failure branch keeps its outcome (blank session) because it already returned None in practice. Touch list: HandoffSession.snapshot, RestoredSessionParts/ManagedSession handoff_snapshot (session_manager.rs:186, :243, :276, :426, :708, :749), LiveSession field and two accessors, AttachEntry.has_handoff_snapshot (attach_flow.rs:62, :82, :286, :479), the legacy drain and the `if let Some(snapshot) = legacy_snapshot` arm in take_session_replay, PriorHandoffSession and the v4 test in handoff_tests.rs, the fixtures at state_dump.rs:365 and session_manager.rs:1476, and lat.md. Compiler will find every use.

## state-dump-projection-1: The crash-recovery dump is decoded with the full handoff decoder, so it fails exactly when the handoff fails, and is then deleted

- **Lane:** stability (6 persistence evolution (correlated failure of the fallback))
- **Reviewer verdict:** Partially confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/state_dump.rs:226-234 (rejected dump is removed)`
- `crates/scribe-server/src/state_dump.rs:242-250 (decode_dump: full HandoffState + version gate)`
- `crates/scribe-server/src/state_dump.rs:257-263 (recovered_map_from_state reads two fields)`
- `crates/scribe-server/src/env_store/gc.rs:54-66 (existing narrow-projection reader of another crate's file)`

**Evidence**

The dump exists so a cold start can give replayed panes their scrollback back. Recovery uses only sessions[].env_envelope_id and sessions[].session_replay, but decode_dump deserializes the entire HandoffState (ledger, CI windows, AI state, image state, trees) and applies the handoff version gate; on any error the file is deleted. The repository already has the right pattern next door: gc.rs reads the client's snapshot through a two-field struct and says why.

**Why it matters**

When an upgrade's handoff fails on a decode skew (handoff-golden-1), postinst cold-restarts; the old server writes a final dump at shutdown, and the new server then decodes that dump with the same types that just rejected the handoff. The one safety net for scrollback fails for the same reason as the primary path and erases the evidence. Any future skew in a field the dump does not need has the same effect.

**What the auditor ruled out**

Module docs (state_dump.rs:1-27) say workspace and window state in the dump is 'deliberately ignored on load', which supports reading less, not more. Named msgpack lets a projection struct skip unknown keys without decoding their values. The version gate is described as mirroring the upgrade receiver, but nothing downstream of the two fields depends on the version.

**Proposed change**

In state_dump.rs add `struct RecoveredDump { sessions: Vec<RecoveredDumpSession> }` and `struct RecoveredDumpSession { #[serde(default)] env_envelope_id: Option<String>, #[serde(default)] session_replay: Option<SessionReplay> }`; decode_dump returns RecoveredDump and recovered_map_from_state consumes it. Drop the version gate for the dump, or keep it only as a log line. Leave the file in place on decode failure, matching the doc comment at 204-207.

**Pinned by**

Existing state_dump tests at 397-445 (round trip, future-version rejection: the latter changes meaning and must be rewritten). New: a dump whose transfer_ledger or ai_state is undecodable still yields the replay map.

**Enables / depends on**

Independent of the handoff work; can land first.

**Reviewer: what was re-checked**

Code claims hold: decode_dump (state_dump.rs:242-250) deserializes the full HandoffState and applies handoff_version_accepted; recovered_map_from_state (:257-263) uses only env_envelope_id and session_replay; a rejected dump is removed (:227-233). The correlated-failure argument is valid: a decode skew that vetoes the handoff would reject the dump the old server writes at SIGTERM (lat.md/server.md:1068 confirms the final dump on stop). But the gate and the deletion are deliberate and documented, not an accident: lat.md/server.md:1036 says decode_dump 'gates the payload's declared version through the same handoff_version_accepted an upgrade receiver applies, and a rejected dump is deleted', and the test dump_rejects_foreign_versions_and_keys (state_dump.rs:428-443) carries a lat anchor for exactly that. The trigger is also conditional on the hypothetical future skew in handoff-golden-1; with today's types nothing fails.

**Reviewer: corrections**

The doc comment at state_dump.rs:204-207 ('The file is left in place') describes the success and unreadable-file paths; the reject path's deletion is the documented behavior, so the proposal changes a stated design point rather than fixing a mismatch. Severity should be read as loss of scrollback on an already-failed upgrade, not session loss.

**Reviewer: assessment of the proposal**

The projection struct is correct and cheap: named msgpack plus serde's default of ignoring unknown keys means RecoveredDump { sessions: [{ env_envelope_id, session_replay }] } decodes any payload whose SessionReplay is readable, matching the pattern at env_store/gc.rs:54-66. Keeping the file on decode failure is harmless since the next dirty dump supersedes it. Dropping the version gate needs the lat.md section and the anchored test rewritten, and a decision on rollback: a dump from a newer build would then be consumed if its SessionReplay decodes. Reasonable middle: keep refusing versions above HANDOFF_VERSION via a `version` field on the projection, drop the lower bound and the full-struct decode. Independent of the handoff work as claimed.

## Examined and found sound

- Positional msgpack: none in production. Every encode is to_vec_named (framing.rs:60, remote-core framing.rs:39, handoff.rs:493, state_dump.rs:130, envelope.rs:46, settings/server_action.rs:53); the single rmp_serde::to_vec is a test helper encoding a bare string (agent.rs:441).
- serde(default)/skip_serializing_if on positional structs: not applicable since v6; handoff_tests.rs:776-828 still proves the appended ai_launch_origin field decodes from a positional layout, which is harmless belt and braces.
- REMOTE_PROTOCOL_VERSION exact match (protocol.rs:68, 14 bumps): documented policy in lat.md/protocol.md:704-716 and 837, typed mismatch names both versions, and discovery keeps mismatched peers as disabled rows. Strict but coherent.
- Handoff new-to-old (downgrade) direction: fails safe. An unknown key is ignored and then refused by the version gate (image_state, v7); an unknown enum value fails decode; either way no ACK is sent and the old server keeps serving (handoff.rs:363-375).
- Content-derived handoff version under-declares (WaitingForBackground and newer move variants still say v6): only a documentation inconsistency because decode fails safe; folded into enum-evolution-fanout-1 rather than reported separately.
- BinaryOutput opt-in for PtyOutput/SessionReplay (framing.rs:90-174): capability-gated, tolerant visitor accepts both encodings, and the test at 192-242 checks an old decoder against both.
- env_store envelope (envelope.rs:1-80): explicit version byte in a fixed header, named msgpack body whose fields are all serde-default (delta.rs:87-92).
- Trusted-device and trusted-network stores (lan/trust.rs:196-200, lan/network.rs:351-354): version is written and checked, owner checked; the model restore_state should follow.
- env_store/gc.rs reading the client's restore TOML: a deliberate two-field projection that suppresses the sweep on any parse failure (gc.rs:15-21, 54-66). Sound.
- Config evolution on the reader side: unknown keys ignored, renamed values aliased (config.rs:180, 938, 2237), retired keys parse and drop on save (test at 2739), writes are atomic since 49cd57d6. The problem is only the server's startup policy (server-config-veto-1).
- Server handling of undecodable client frames (ipc_server.rs:5076-5081, 6370-6375) and mirror_stream.rs:129: skip only when the frame was fully consumed, fail closed on I/O and oversize. Correct.
- IPC golden fixture requiring byte equality with the current encoder (ipc_fixtures.rs:99-107): it churns (11 regenerations) but that is what makes the Hello/Welcome struct extraction provably byte-identical.

## Not covered

Mobile session profile and the Flutter app: I read scribe-remote-core framing.rs and project.rs only; session.rs/frame.rs version negotiation and the Dart mirror were not audited. terminal_image_handoff.rs (187 lines) and SessionImageHandoff's own field evolution were not read beyond its use in HandoffSession and the scribe-test compatibility evidence. profiles.rs, settings/state.rs and mirror_size.rs persistence were only grepped. I did not diff the full HandoffState type closure at every release tag, only HandoffCiWindow and CiRunState at five tags, so 'no historical old-to-new break since v6' is a sample, not a proof. The handoff transport itself (single blocking sendmsg of up to 256 MiB inside an async fn, short-write handling at handoff.rs:757-771) looked worth a concurrency review but is outside this lens. .beads/interactions.jsonl holds only field-change events without titles and `bd` is not installed here, so I could not confirm whether any of these items is already tracked; keyword greps found nothing. No tests or builds were run, per the rubric.
