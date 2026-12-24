# Audit findings: server-ipc-a

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Audited crates/scribe-server/src/ipc_server.rs 1-7800 in full, plus the callers and child modules needed to verify findings.

Owned-state clusters:
- Output delivery (174-632, 2117-2846): per-session AttachedSinks with the Buffering/Live sink state machine; per-connection bounded OutputQueue with one drain task.
- Share registry and claim (722-1246, 5609-6309): WindowShare, Participant, ControlState, Hello resolution.
- Session registry entry (1376-1861): LiveSession (40 fields) and its reader twin PtyReaderState.
- Remote transports (2080-2225, 2848-4580): RemoteControl, TransportControl, SeverRegistry, supervisor, mutual-TLS accept and approval gate.
- Local admission, establish, read loop, detach, dispatch (1982-2078, 4752-5370, 6311-7798).

IpcServerState is a Clone bag of 17 Arc handles used as a service locator.

Inferred lock order (tokio): workspace_transfers gate, then ci_views, then live_sessions, then window_shares, then workspace_manager. Every nested acquisition I found conforms. The documented rule that no registry guard spans an await has one live violation, outside my line range (finding 3). Per-session order: image seam before Term; input_handoff before pty_write. Std leaf locks, never across an await: client_writer (sinks) then OutputQueue.inner; image_sharing; resize_pacer; RemoteControl sharing, devices and peer handle; trusted stores.

Backpressure:
- OutputQueue: droppable lane 4 MiB, shed then replay; total 16 MiB or 8192 frames, shed then close.
- BufferedFrames: same caps, drops replaceable frames and resyncs.
- Local admission: three semaphores (64 pending, 32 client, 16 transient).
- Remote: per-transport caps of 8 connections and 64 handshakes.
- Remote input: 1024 frames or 8 MiB.
- Unbounded: per-session clipboard command channel and reader event channel, both drained in the reader's select.

The six child modules are feature slices that import parent privates; they are not split by owned state.

## server-ipc-a-session-core-1: LiveSession mixes shared handles with registry-locked metadata; about 10 bespoke handle bundles copy it and one copy has gone stale

- **Lane:** maintainability (god type that is a hotspot (lens 2) / duplicated state)
- **Reviewer verdict:** Confirmed; value 4/5; effort L; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 5/5, confidence 4/5; effort L; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/ipc_server.rs:1624-1756 (LiveSession, 40 fields)`
- `crates/scribe-server/src/ipc_server.rs:1376-1483 (PtyReaderState)`
- `crates/scribe-server/src/ipc_server.rs:1761-1798 (SessionExitHandles, AttachSessionData, TerminalGridTarget)`
- `crates/scribe-server/src/ipc_server.rs:9209-9262 (SharedSessionHandles)`
- `crates/scribe-server/src/ipc_server.rs:9364-9388 (PtyReaderInputs)`
- `crates/scribe-server/src/ipc_server.rs:9684-9691 (LegacyInputHandles)`
- `crates/scribe-server/src/ipc_server/mobile_control.rs:22-35 (Target)`
- `crates/scribe-server/src/agent_api/mod.rs:502-509 (AgentSessionTarget)`
- `crates/scribe-server/src/ipc_server.rs:10576-10588 (repair_session tuple)`
- `crates/scribe-server/src/ipc_server.rs:14525-14535 (current_window_size)`
- `crates/scribe-server/src/ipc_server.rs:10397-10404 (handle_resize)`

**Evidence**

LiveSession holds two kinds of state. About 21 fields are fixed at creation: Arc handles (pty_write, term, term_commit, terminal_images, search_cache, client_writer, image_sharing, attachment, exit_gate, input_authority, input_handoff, resize_fd, three atomics) plus plain values such as child_pid. About 17 are plain metadata mutated under the global live_sessions write lock (title, cwd, ai_state, prompt_state, focused_issue, cell size, workspace_id and so on).

Because the handles are individual fields, each consumer defines its own bundle and clones a subset under the guard. I counted SharedSessionHandles, PtyReaderInputs, PtyReaderState (12 of the same Arcs), AttachSessionData (14 fields), TerminalGridTarget, SessionExitHandles, LegacyInputHandles, mobile_control::Target, AgentSessionTarget, StagedHandoffSession and session_layout::Staged, plus ad-hoc tuples in repair_session, session_access.rs:64-72 and handle_search_request. There are 44 `Arc::clone(&session.…)`-style sites across 6 files.

Churn: `git log -L1624,1756` shows 25 commits since July, 10 of them fixes. The scratchpad xray lists start_session at 30 commits.

Concrete drift: cell size exists three times. LiveSession.cell_width (1694) is updated on attach (1817) and resize (10403). The grid observer is updated alongside. PtyReaderState.cell_width (1463) is assigned once at 9487 and never again; an exhaustive grep finds no other write. current_window_size (14525-14535) answers TextAreaSizeRequest from that copy. After any zoom or font change, or a reattach from a client with different cell pixels, the pixel-size reply uses the session-creation cell size while TIOCGWINSZ reports the new one.

**Why it matters**

Adding one per-session shared handle means editing SharedSessionHandles, the LiveSession constructor (9288), PtyReaderInputs, PtyReaderState, and each bundle that needs it. Recent additions that paid this cost: input_authority, input_handoff, terminal_images, search_cache, exit_gate.

Plain state duplicated across the registry entry and the reader has no sync path, as the cell-size copy shows.

Metadata sits inline in the global map, so a per-session write such as a Resize cell-size store (10397) takes the registry-wide write lock.

**What the auditor ruled out**

Checked whether the reader copy is refreshed another way: grep for `state.cell_width` and `.cell_width =` across the file finds only the init at 9487 and the read at 14532. The observer handle is updated but is not what current_window_size reads. lat.md/server.md:211 documents stage-under-guard as intended, which confirms the bundles are deliberate workarounds for this shape. Spec 017 #53 (/proc readlink) is a non-goal and is not re-reported. Nothing in .beads tracks this.

**Proposed change**

1. Add `struct SessionCore` in a new child module `ipc_server/session_core.rs`. It holds every handle that is immutable after creation, including resize_pacer and clipboard_command_tx. Its constructor is today's SharedSessionHandles::new.
2. LiveSession becomes `{ core: Arc<SessionCore>, meta: SessionMeta, pty, handoff_snapshot, _slot }`. PtyReaderState holds `core: Arc<SessionCore>` instead of 12 fields.
3. Replace the bundles one at a time with `Arc<SessionCore>` plus the few metadata copies each needs. A registry lookup becomes `get(id).map(|s| Arc::clone(&s.core))`.
4. Separate one-line behaviour fix: make cell size a single atomic in SessionCore, or read it from the grid observer in current_window_size.

**Pinned by**

Existing tests: shared_attach_preserves_the_grid_and_in_flight_desktop_input, a_stale_trailing_resize_never_lands_on_a_fresh_attach, overflow_resync_preserves_the_final_echo_only_for_the_stalled_sink, the handoff_tests suite, and ipc_server/tests/session_input.rs and session_graphics.rs. New characterization test for step 4: resize with a changed cell size, then assert the TextAreaSizeRequest reply uses it.

**Enables / depends on**

Makes finding 3 (no await under the registry guard) trivial to satisfy, since nothing needs the guard after one Arc clone. Prerequisite for moving the PTY reader out of ipc_server.rs.

**Reviewer: what was re-checked**

Re-read crates/scribe-server/src/ipc_server.rs:1624-1756 (LiveSession), 1376-1483 (PtyReaderState), 1761-1798, 9209-9261 (SharedSessionHandles), 9288-9337 (constructor plus PtyReaderInputs literal), 9455-9496 (spawn_pty_reader), 10397-10404, 10570-10625 (repair_session tuple), 14525-14535, ipc_server/mobile_control.rs:22-35, ipc_server/session_access.rs:64-72, agent_api/mod.rs:500-509. The shape holds: one new shared handle is threaded through SharedSessionHandles -> LiveSession literal -> PtyReaderInputs -> PtyReaderState, and PtyReaderState repeats 12 of the same Arcs. The cell-size drift is real: grep of cell_width over the file shows the reader copy written only at 9487 and read only at 14532; current_window_size is the sole answer to SessionEvent::TextAreaSizeRequest (13764-13765), while LiveSession.cell_width is rewritten at 1817 and 10403 and the grid observer at 1819/10814. After a zoom or a reattach with different cell pixels, the CSI 14 t reply is computed from creation-time cell pixels; image tools that size from it get wrong geometry. `git log -L1624,1756` since July gives 25 commits, 12 with a fix subject (auditor said 10). No tracking found: spec 017 and spec 022 do not mention it, and .beads holds only interactions.jsonl in-tree.

**Reviewer: corrections**

LiveSession has 43 fields, not 40. AttachSessionData has 15 fields, not 14. session_layout::Staged (session_layout.rs:19-23) holds window/tree/session ids and is not a handle bundle. My count of Arc::clone(&session|live.x) sites is about 46 across 7 files (25 in ipc_server.rs, 9 mobile_control, 5 attach_flow, 4 session_access). Roughly half of the 25 struct commits added plain metadata (title, icon_title, focused_issue, prompt_state, shell_tool, env ids), which the proposed split does not make cheaper.

**Reviewer: assessment of the proposal**

Workable, but three couplings need care. (1) clipboard_command_tx must not move into a core the reader also holds: 12767-12776 documents that the only sender is LiveSession's and the channel closes when the registry entry drops (spec 017 US1-3). The reader parks on a closed channel so it would still function, but that invariant and its doc would silently change. Keep the tx, resize_pacer, pty and _slot on the registry entry. (2) resize_fd in a reader-held core extends a master-fd dup's life to reader exit (see 1389-1392); harmless given cancellation, but it is a drop-order change the compiler will not check. (3) AgentSessionTarget and mobile_control::Target are deliberately narrow post-authorization copies (agent_api/mod.rs:500-501); handing them a whole Arc<SessionCore> widens reach. Keep them as narrow views built from the core. Smaller change with most of the payoff: fix the bug alone by reading cell size from the grid observer or a shared atomic (S), then make SharedSessionHandles itself the Arc'd struct shared by LiveSession and PtyReaderState (M), which removes PtyReaderInputs and the 12 duplicated fields without touching the other bundles.

## server-ipc-a-conn-caps-1: Hello capability bits live in two homes behind four copy-pasted enums and a pass-through struct

- **Lane:** maintainability (change amplification / duplicated source of truth (lens 1))
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk low
- **Auditor scores:** Interest 4/5, Exposure 5/5, confidence 5/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/ipc_server.rs:806-860 (four Capability enums, SessionControlSupport)`
- `crates/scribe-server/src/ipc_server.rs:864-962 (Participant, new, from_claim)`
- `crates/scribe-server/src/ipc_server.rs:2256-2275 (OutputQueueShared atomics)`
- `crates/scribe-server/src/ipc_server.rs:2396-2459 (setters, compatible_message)`
- `crates/scribe-server/src/ipc_server.rs:2735-2752 (spawn_output_queue initialiser)`
- `crates/scribe-server/src/ipc_server.rs:4901-4971 (claim_hello_window)`
- `crates/scribe-server/src/ipc_server.rs:5612-5667 (HelloClaim, welcome_message)`
- `crates/scribe-server/src/ipc_server.rs:6148-6182 (test shim claim_window)`
- `crates/scribe-server/src/ipc_server.rs:4500-4507 (push_lan_approval_dismiss)`

**Evidence**

What one connection advertised in Hello is stored in two places, chosen by whether the reader runs inside a sync lock.

- Five atomics on OutputQueueShared: binary_output, image_capabilities (hand-packed u32), pi_provider, ai_background_wait, lan_approval_dismiss.
- Six fields on Participant: clipboard_gating, ci, agent_api, workspace_transfer, workspace_move, tab_transfer.

The Participant ones go through four byte-identical two-variant enums, each with its own `From<bool>` (806-852). HelloClaim carries them as a pass-through, and the test shim at 6157-6169 must list every one.

Enforcement also comes in three styles: downgrade inside enqueue (compatible_message, for pi and background-wait), a check at the call site (4503 for lan_approval_dismiss; participant checks for the transfer bits), and subscription (ci).

Receipt: commit 117b0716 added one bit, lan_approval_dismiss. In ipc_server.rs it touched the struct field, a setter, a getter, the initialiser, the Hello destructure, the store call and a test literal (now at 15676). It also touched three scribe-test files that spell out Hello in full. About 24 full Hello literals exist across crates.

Frequency: of the 29 commits on the establish region (4752-5370) since July, about 10 add a capability (pi_provider, ci_run_bar, agent_api, terminal_images, workspace_transfer, workspace_move, tab_transfer, ai_background_wait, lan_approval_dismiss, binary_output). The scratchpad xray lists handle_client_hello at 28 commits and claim_hello_window at 22.

**Why it matters**

Each new protocol capability costs 6 to 9 server edits and a choice of home. A capability read from both a sync fan-out and a share lookup ends up in both. The author must also pick an enforcement style. Only two of the bits are enforced centrally, so a second sender of a call-site-gated frame such as LanApprovalDismiss must remember to re-check.

**What the auditor ruled out**

The comments at 2264-2267 and 4852-4853 explain the atomics: image fan-out runs under the std sink lock. That justifies lock-free reads, not two homes. I checked whether any bit changes after Hello: every setter is called only from claim_hello_window (4933-4951), image_sharing_probe.rs:79 and tests. session_controls is set later by SessionControlsReady and is excluded. lat.md/protocol.md:714 documents additive Hello/Welcome negotiation as the intended local-socket mechanism, so the mechanism stays; only its storage is at issue.

**Proposed change**

1. New `ipc_server/capabilities.rs` with `#[derive(Clone, Copy, Default)] struct ConnectionCaps` holding binary_output, images, pi_provider, ai_background_wait, lan_approval_dismiss, clipboard_gating, ci_run_bar, agent_api, workspace_transfer, workspace_move and tab_transfer, plus `ConnectionCaps::from_hello(&ClientMessage)`.
2. Store it once in OutputQueueShared as `OnceLock<ConnectionCaps>` (default all-false) with `OutputSink::caps()`. Delete the five atomics, pack/unpack_image_capabilities and the per-bit setters.
3. Participant keeps one `caps: ConnectionCaps` copy. Delete the four enums. HelloClaim shrinks to window id, intent, controller, caps and attached_ids.
4. Move the lan_approval_dismiss check into compatible_message so every downgrade or withhold rule sits in one match.

**Pinned by**

old_client_output_reports_background_wait_as_processing; pi_task_label_uses_the_generic_wire_variant_not_codex_legacy; agent_snapshot_background_wait_is_negotiated_without_hello (tests/agent_compat.rs); cross_window_tab_move_without_tab_transfer_capability_refuses; workspace_move_rechecks_capability_control_and_handoff_without_mutation; ci_updates_reach_only_capable_clients_rooted_in_the_repo; the LanApprovalDismiss test near tests/session_observer.rs:887.

**Enables / depends on**

Pairs with a Default or builder for ClientMessage::Hello in protocol.rs (protocol auditor's scope) to cut the scribe-test co-change: daemon.rs 18 and ipc_fixtures.rs 11 co-changes with ipc_server.rs.

**Reviewer: what was re-checked**

Re-read ipc_server.rs:806-962, 2256-2459, 4849-4971, 5612-5667, 5735-5745, 6148-6182, 4500-4507. Five Hello bits live as atomics on OutputQueueShared (2263-2274) and six as Participant fields (882-898). The four two-variant enums at 806-852 are byte-identical apart from the name. HelloClaim (5612-5637) is a pass-through and the test shim at 6157-6169 lists every field. Setters are called only from claim_hello_window (4933-4951), image_sharing_probe.rs:79 and tests; Hello is handled once per connection (only match at 5007). Enforcement is in three styles as stated: compatible_message at 2426-2459, a call-site check at 4503, and readers under the shares lock at 7971, 8045, 8294, 8344, 12493. Commit 117b0716 (2026-12-17) touched ipc_server.rs in 9 hunks plus scribe-test daemon.rs, ipc_fixtures.rs and workspace_transfer.rs for one bit. The comments at 2264-2267 and 4852-4853 justify lock-free reads, not the split. Not tracked in spec 017 or 022.

**Reviewer: corrections**

The auditor missed why the four enums exist: clippy.toml:8-9 sets max-fn-params-bools = 1 and max-struct-bools = 2, with pedantic at deny (Cargo.toml:187). Participant already has one bool (clipboard_gating), so more bools would trip struct_excessive_bools; the enums are a lint workaround, not accidental copy-paste. Image capability is not a raw Hello bit: it is effective_connection_subset(advertised, images_master_enabled()) at 4858 and that derived value goes into Welcome. I count 27 `ClientMessage::Hello {` occurrences across crates (12 inside protocol.rs), close to the claimed 24.

**Reviewer: assessment of the proposal**

The direction is right, but step 1 as written (a struct of 11 bool fields) fails `just clippy` or needs a new suppression that the lint-suppressions ratchet counts. Use a bitset newtype instead, for example ConnectionCaps(u16) with a Cap enum and has(Cap). That also makes OnceLock unnecessary: one atomic word on the queue keeps the existing lock-free reads and keeps the per-bit test setters working (ipc_server.rs:16098, 16123, 16169, 16208, tests/session_observer.rs:887, image_sharing_probe.rs:79), which a set-once OnceLock would break. from_hello must take the image master switch as an input. Moving the lan_approval_dismiss withhold into compatible_message is fine; there is one sender today. Participant can only read caps from the writer synchronously after the SharedWriter mutex is removed (finding writer-mutex-1); until then it keeps a Copy of the bitset.

## server-ipc-a-registry-guard-1: Config reload holds the live-session registry guard across every session's Term lock; the rule is convention-only across about 230 sites

- **Lane:** stability (guard held across .await / lock discipline in comments (lens 4))
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 3/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/ipc_server.rs:11646-11671 (handle_config_reloaded)`
- `crates/scribe-server/src/ipc_server.rs:11735-11759 (apply_reload_to_sessions)`
- `crates/scribe-server/src/ipc_server.rs:645-654 (LiveSessionRegistry lock-order doc)`
- `crates/scribe-server/src/ipc_server.rs:6623-6641 (detach_sessions, the compliant shape)`
- `crates/scribe-server/src/ipc_server.rs:7180-7188 (handle_move_session, nested order)`
- `crates/scribe-server/src/ipc_server.rs:7092-7094 (ConfigReloaded dispatch, no remote gate)`
- `crates/scribe-server/src/attach_flow.rs:365-405 (take_session_replay)`
- `lat.md/server.md:211`

**Evidence**

The documented rule (ipc_server.rs:648-653, lat.md/server.md:211, session_exit.rs:43) is: live_sessions before workspace_manager, and neither held across an `.await`.

I scanned every bound guard and statement-temporary guard on the three registries in ipc_server.rs and its child modules. Every nested acquisition follows the order transfer gate, ci_views, live_sessions, window_shares, workspace_manager.

One violation of the no-await half remains, outside my 1-7800 range but found under my lock lens. handle_config_reloaded takes `live_sessions.read()` at 11646 and, still holding it, awaits apply_reload_to_sessions at 11669. That function does `session.term.lock().await` for every session in turn (11743).

The Term lock is held for tens of milliseconds by the replay snapshot on the blocking pool (attach_flow.rs:359-362 says so), and also by PTY ingress and the search snapshot. tokio's RwLock is write-preferring, so one queued `live_sessions.write()` (a Resize, CreateSession, close, or set_focused_issue) then blocks every later reader, including each KeyInput lookup, until the walk ends.

ConfigReloaded is sent by every window on every accepted reload (lat.md/client.md:4860) and is not gated to local connections (7092).

Receipt for the bug class: commit 49cd57d6 (2026-09-11, 'harden ... registry lock discipline') fixed exactly this in the disconnect path and the handoff walk, with the message 'a detach or handoff cannot stall every attach, create, and close'. The same commit touched the reload handler and left this instance.

Scale: 88 live_sessions, 85 window_shares and 57 workspace_manager acquisition sites in ipc_server.rs (tests/ directory excluded). All use tokio guards, which are Send, so the compiler cannot flag an await under them.

**Why it matters**

Trigger: a config reload, or one ConfigReloaded per window, while any session is replaying, searching or busy, with any registry writer queued. All sessions' input and attach stall for the sum of the Term waits.

I checked for deadlock: no path holds a Term guard while acquiring a registry, so this is a stall, not a deadlock.

Structurally, the next handler that needs a per-session async lock will reintroduce the same bug, because nothing but review enforces the rule.

**What the auditor ruled out**

Read handle_config_reloaded and apply_reload_to_sessions for a justifying comment; there is none. Checked spec 017: US1-1 covers the close path, and the reload handler is not dispositioned. Checked that the handler's other work under the guard is sync (wm nested write, image master switch); only the Term loop awaits. Scanned 15,700 production lines and six child modules for other violations and found none.

**Proposed change**

Small fix: in handle_config_reloaded, stage under the guard into a Vec of (SessionId, Arc<Mutex<Term>>, scrollback atomics, clipboard_command_tx), drop the guard, then run the Term loop. This is the same shape as LiveSession::stage_for_handoff.

Structural follow-up: wrap the three registries in newtypes (`LiveSessions`, `Shares`, `Workspaces`) whose only accessors take sync closures, `with(|map| …)` and `with_mut(|map| …)`. An await under the guard then cannot compile. The file already uses this idea for ClientWriter, which is a std mutex 'so the compiler enforces' it (555-559). Migrate call sites incrementally, starting with live_sessions.

**Pinned by**

No existing test pins reload against a held Term. Add one: hold a session's Term lock, send ConfigReloaded, and assert a concurrent `live_sessions.write()` completes before the Term is released. Existing guards for the area: workspace_transfer_commits_atomically_and_severs_source_attachments, a_stale_source_disconnect_cannot_detach_the_destination.

**Enables / depends on**

The small fix is independent. The closure-based registries (M to L) become nearly mechanical after the SessionCore split in finding 1.

**Reviewer: what was re-checked**

Re-read ipc_server.rs:11619-11694 and 11735-11759. `let sessions = live_sessions.read().await` at 11646 is held until drop at 11671, across workspace_manager.write().await (11649), a sync /proc readlink per cwd-less session (11652), and apply_reload_to_sessions(...).await (11669), which does session.term.lock().await.set_options(...) for each session in turn (11743). The rule is documented at 648-653 and lat.md/server.md:211, and detach_sessions (6628-6640) shows the compliant stage-then-await shape with a comment citing the rule. attach_flow.rs:359-362 confirms the Term lock is carried into a blocking-pool task for tens of milliseconds. tokio RwLock is FIFO-fair, so a queued writer blocks later readers. ConfigReloaded has no remote gate (6776 routing, 7092-7094 handler). I ran my own scan of bound registry guards followed by an .await in ipc_server.rs, its child modules, attach_flow, hook_ingress, agent_api, github_ci and mirror_stream: every other hit is an in-order nested registry acquisition; this is the only foreign await under a registry guard. Commit 49cd57d6 (2026-09-11) is the prior fix of the same class. Spec 017 does not disposition the reload handler.

**Reviewer: corrections**

Site counts are lower than stated: I count about 145 read()/write() acquisitions in production ipc_server.rs (49 named live_sessions, 46 window_shares, 45 workspace_manager) plus 37 in the child modules, about 180 rather than 230. The literal rule 'neither held across an .await' is already broken in the nominal sense by every nested ordered acquisition (about 15 sites, e.g. 7181-7182, 8037-8039, 8691-8693, 14962-14967), so the operative rule is 'no await other than the next registry in order'. Impact is a bounded stall (sum of Term waits, typically tens of ms per busy session), not a deadlock; I would rate severity 2 to 3 and likelihood 2.

**Reviewer: assessment of the proposal**

The small fix works and is safe: keep the workspace seeding and apply_image_master_switch under the guard (both sync), stage (id, Arc<Mutex<Term>>, the two scrollback atomics, clipboard_command_tx clone) into a Vec, drop the guard, then run the Term loop. A session inserted between staging and the loop is built from the already-invalidated config (set_scrollback_lines at 11643 runs first), so none is missed. The structural follow-up does not work as stated: sync-closure-only accessors cannot express the sites that nest live -> shares -> workspace acquisitions for atomic commits (7181, 8037-8039, 8335-8337, 8691-8693, 10865/10872, 14962-14967, agent_api/world.rs:147-149), because the inner lock is itself an await. It needs either a combined accessor that takes all needed registries in order, or a switch to a sync RwLock whose !Send guard makes the compiler reject awaits (the trick already used for ClientWriter and OutputQueueShared). That second option changes fairness and blocking behaviour and is its own medium-risk project. Only the small fix is recommended now.

## server-ipc-a-message-policy-1: 62 ClientMessage variants are classified by about ten non-exhaustive lists; authorization is opt-in

- **Lane:** maintainability (parallel match blocks over one enum (lens 1) / invariant by convention (lens 3))
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/ipc_server.rs:5115-5123 (needs_established_window)`
- `crates/scribe-server/src/ipc_server.rs:5133-5154 (is_transient_first_frame)`
- `crates/scribe-server/src/ipc_server.rs:5187-5263 (establish_local_first_frame)`
- `crates/scribe-server/src/ipc_server.rs:5280-5369 (establish_local_lan_first_frame, wildcard at 5368)`
- `crates/scribe-server/src/ipc_server.rs:5800-5827 (handle_legacy_client)`
- `crates/scribe-server/src/ipc_server.rs:6240-6253 (requires_window_control)`
- `crates/scribe-server/src/ipc_server.rs:6279-6309 (share_connection_may_type)`
- `crates/scribe-server/src/ipc_server.rs:6744-6838 (dispatch_message)`
- `crates/scribe-server/src/ipc_server.rs:6997-7028 (session_message_is_authorized)`
- `crates/scribe-server/src/ipc_server.rs:7125-7127 (CloseWorkspace arm)`
- `crates/scribe-server/src/ipc_server.rs:7714-7719 (is_app_lifecycle_request)`
- `crates/scribe-server/src/ipc_server/remote_input.rs:33-40 (is_input)`

**Evidence**

One message's policy is spread over these lists, all `matches!` or matches with wildcard arms:

- needs_established_window
- is_transient_first_frame, whose own doc at 5131-5132 concedes it can drift from the establish arms
- the two establish_local_* matches
- requires_window_control
- share_connection_may_type
- the routing arms of dispatch_message, plus five sub-dispatchers that each end in `other => debug!("ignored …")`
- session_message_is_authorized
- remote_input::is_input
- is_app_lifecycle_request

The compiler forces none of them when a variant is added. A script comparing protocol.rs with the routing arms shows 17 of 62 variants are not named in dispatch_message. Three of those (SessionControlsReady, ReclaimSession, SessionControlDecision) are handled by the wildcard's own dispatcher; the other 14 are dropped there at debug level.

Defaults are permissive:
- A local first frame missing from the transient list falls to handle_legacy_client (5368), which registers a whole WindowShare for it (5813-5820).
- A mutating message missing from requires_window_control is not barred for a takeover-displaced connection.

Current instances of the second: MoveSession, CreateWorkspace, ReportWorkspaceTree and CloseWorkspace are absent from that list. The CloseWorkspace arm (7125-7127) has no ownership or remote check at all; any established connection can drop any empty workspace by id. ConfigReloaded is accepted from remote peers (7092).

Receipt: commit 7bbbd634 'fix: repair standalone CLI action dispatch' fixed this drift for ListWindows and DispatchAction, which were being treated as legacy claims. The predicates have been hand-extended by feature commits since: `git log -L` shows 7 commits on requires_window_control and 7 on is_transient_first_frame. Since July: dispatch region 19 commits, establish region 29 commits with 9 fixes.

**Why it matters**

Adding a ClientMessage variant requires remembering up to ten places. Forgetting one is silent: the message is dropped at debug level, a phantom window is registered, or a mutation is accepted from a connection that lost control.

protocol.rs and ipc_server.rs co-change 25 times since mid-August (coupling.txt), so this cost is paid often.

**What the auditor ruled out**

Tried to show a real leak. RequestSnapshot from a displaced connection is safe: repair_session only serves a writer still present in the session's sinks (10596). CloseWorkspace only removes empty workspaces (workspace_manager.rs:243-259), so impact is low. Remote peers are mutually authenticated approved devices. The legacy no-Hello claim is still intended for scribe-cli (lat.md/server.md:17), so the fallback cannot simply be deleted. I report the structure, with CloseWorkspace and ConfigReloaded as the concrete unguarded arms.

**Proposed change**

New `ipc_server/message_policy.rs` with one exhaustive, wildcard-free `fn policy(&ClientMessage) -> MessagePolicy`. The struct has four fields:
- `first_frame`: Hello, Transient, LegacyClaim, NeedsWindow, MirrorAttach, or RemoteProbe.
- `route`: Session, Workspace, Window, Clipboard, Mirror, SessionControl, LocalQuery, or PreHelloOnly.
- `gate`: None, WindowControl, LocalOnly, or AppLifecycle.
- `session`: Option<SessionId>.

Re-express the existing predicates as one-line readers of it, keeping their names and call sites. Make dispatch_message switch on `route`. Replace the `other =>` fall-through to handle_legacy_client with an explicit LegacyClaim list. Then classify CloseWorkspace, MoveSession and ReportWorkspaceTree as WindowControl and ConfigReloaded as LocalOnly, as deliberate, reviewed behaviour changes.

**Pinned by**

agent_requests_are_transient_local_actions; authoritative_session_owner_allows_legacy_unmapped_and_rejects_other_windows; a_remote_claim_takes_over_under_take_control_and_only_joins_a_share; the func/cli-smoke E2E. Add a table test that builds one value per variant and snapshots policy(), so the refactor itself is provably neutral.

**Enables / depends on**

Gives the protocol auditor's 'new IPC message needs N edits' finding a single server-side landing point.

**Reviewer: what was re-checked**

Re-read ipc_server.rs:4989-5089, 5115-5154, 5181-5263, 5274-5369, 5800-5827, 6240-6309, 6727-6838, 6997-7028, 7111-7168, 7711-7719 and ipc_server/remote_input.rs:33-40. ClientMessage has 62 variants (counted in protocol.rs). Every list named is a matches! or a match ending in a wildcard; dispatch_message ends in `other => dispatch_session_control_message` (6836), which logs unknowns at debug (6739). The fallbacks are permissive as described: 5368 sends any unlisted local first frame to handle_legacy_client, which registers a WindowShare (5813-5820). CloseWorkspace at 7125-7127 calls close_workspace with no ownership, controller or remote check; workspace_manager.rs:243-259 limits it to empty workspaces. ConfigReloaded is ungated for remote peers. requires_window_control (6240-6253) omits MoveSession, CreateWorkspace, ReportWorkspaceTree and CloseWorkspace. Commit 7bbbd634 (2026-08-02) is a real fix of first-frame misclassification. This fits constitution principle 5 (default-safe trust boundaries). Not dispositioned in spec 017.

**Reviewer: corrections**

Two of the four 'ungated' handlers do have ownership checks, though not a controller check: handle_move_session calls session_owned_by_window (7176) and handle_report_workspace_tree calls reported_tree_belongs_to_window (7239). The is_transient_first_frame drift is documented as benign at 5131-5132 (a missed arm is charged to the client pool, 'never a leak'). The 14 variants 'dropped at debug level' are pre-Hello-only frames (Hello, HookEvent, AgentRequest, the LAN/trust queries), so dropping them after establishment is intended. The live exposures are therefore narrow: CloseWorkspace of an empty workspace by any established connection, and ConfigReloaded from a remote peer.

**Reviewer: assessment of the proposal**

A single exhaustive classifier is sound and is the only way to get compiler forcing when protocol.rs gains a variant. Three parts of the proposed MessagePolicy do not fit: (1) `session: Option<SessionId>` cannot represent FocusChanged (gained and lost), AttachSessions or Subscribe (lists); leave session extraction where it is. (2) share_connection_may_type depends on share mode and participant identity (6284-6307), so it cannot become a one-line reader of a static table; only its message grouping can. (3) Sub-dispatchers still need wildcard arms unless they receive destructured payloads, so 'dispatch switches on route' gives less than it sounds. The match must group variants with or-patterns to stay under cognitive-complexity 15 and too_many_lines 80. Smaller alternative with most of the payoff: one wildcard-free fn returning (first-frame class, gate) that replaces needs_established_window, is_transient_first_frame, requires_window_control and is_app_lifecycle_request, plus the table test; leave routing alone. Do the CloseWorkspace and ConfigReloaded gating as separate, reviewed behaviour changes. ConfigReloaded-as-LocalOnly is safe: a remote client's reload concerns its own config file, not the server's.

## server-ipc-a-attachment-triple-1: 'Connection C is attached to session S' is stored three ways and synced by hand; stale copies are why authorization re-validates in layers

- **Lane:** maintainability (duplicated source of truth (lens 1) / invariant by convention (lens 3))
- **Reviewer verdict:** Partially confirmed; value 3/5; effort L; regression risk high
- **Auditor scores:** Interest 4/5, Exposure 3/5, confidence 3/5; effort L; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/ipc_server.rs:638-643 (AttachedSessionIds, SessionAttachment)`
- `crates/scribe-server/src/ipc_server.rs:274-285 (AttachedSinks)`
- `crates/scribe-server/src/ipc_server.rs:899-902 (Participant.attached_ids)`
- `crates/scribe-server/src/ipc_server.rs:1948-1980 (attached_* helpers)`
- `crates/scribe-server/src/ipc_server.rs:6658-6676 (detach_one_session)`
- `crates/scribe-server/src/ipc_server.rs:6752-6758 (stale attached_ids comment)`
- `crates/scribe-server/src/ipc_server.rs:6955-6961 (session_owned_by_window rationale)`
- `crates/scribe-server/src/ipc_server.rs:8090-8131 (sever_transfer_sinks, finalize_workspace_transfer)`
- `crates/scribe-server/src/ipc_server.rs:13515 (exit cleanup)`
- `crates/scribe-server/src/attach_flow.rs:337`

**Evidence**

The relation has three representations:
1. The session's AttachedSinks contains C's writer.
2. C's AttachedSessionIds, an `Arc<tokio::Mutex<HashSet<SessionId>>>`, contains S.
3. The session's SessionAttachment, a single slot, points at one connection's id set.

Every transition updates them separately. Attach writes all three (attach_flow.rs:337 overwrites the slot). Disconnect removes the sink and clears the slot only when the set empties (6663-6675). A takeover re-points the sinks and leaves the old connection's id set untouched; the code says so: 'stale, never-revoked attached_ids' (6752-6758). A workspace transfer does four manual steps per session and viewer (8095-8098 and 8125-8130).

To let a transfer revoke other viewers' sets, Participant gained its own attached_ids handle (899-902).

Representation 3 was not updated for multi-sink sharing. With two participants attached, session exit removes the id from only the last attacher's set (13515), and the other keeps a dead id.

Because (2) is known to go stale, each feature added a re-validation layer on top of attached_contains, which has 11 call sites: requires_window_control plus connection_may_type for takeover, session_owned_by_window for transfers (the comment at 6955-6961 says the attachment is not trusted), and input generations for mobile control. `attached_ids` appears 83 times in production code.

**Why it matters**

Any new way a session changes hands (takeover, transfer, tab transfer, mobile lease, future moves) must remember to revoke three structures. When one is missed the fix is another authorization layer, not a repair of the relation. Every session-addressed handler pays an extra async mutex lock for a fact the sink set already holds.

**What the auditor ruled out**

Looked for a case where the id set must differ from sink membership on purpose. A displaced client reclaims with a fresh Hello takeover, so stale ids are not needed. Creation seeds sinks, ids and the slot together (9244-9248). Subscribe and RequestSnapshot already cross-check the sink set (10883-10887, 10596). The dead-id leak is harmless, since ids are UUIDs and lookups miss. This is a simplification, not a live exploit.

**Proposed change**

Make AttachedSinks the single source. Add `AttachedSinks::has(&writer)` and a helper `is_attached(live, session_id, writer)`. Replace attached_contains with it. Replace attached_snapshot (used by disconnect at 6505 and clipboard routing at 6923) with one registry scan for sessions whose sinks contain the writer; the registry is capped at 256 sessions.

Then delete AttachedSessionIds, SessionAttachment, Participant.attached_ids, InitialAttachment.attached_ids, and the attached_ids fields of ConnState and ClientDispatchContext. Order: add the helper and assert equivalence in debug builds; migrate readers; then drop the writers.

**Pinned by**

a_stale_source_disconnect_cannot_detach_the_destination; stale_detach_does_not_evict_new_owner; workspace_transfer_commits_atomically_and_severs_source_attachments; attach_sessions_returns_empty_when_registry_has_no_matching_sessions; cwd_report_reaches_only_attached_sinks_and_its_windows_dormant_viewers. The behaviour change is only that stale-attachment cases are denied one layer earlier. Add a test that a takeover-displaced connection fails the attach check itself.

**Enables / depends on**

Shrinks ConnState and ClientDispatchContext and removes one tokio mutex per session-addressed message. Easier after finding 6.

**Reviewer: what was re-checked**

Re-read ipc_server.rs:256-285, 638-643, 899-902, 1948-1980, 6495-6518, 6577-6676, 6752-6758, 6955-6969, 10854-10915, 11490-11515, 13495-13515 and attach_flow.rs:334-338. The three representations and their hand-syncing are as described. attach_flow.rs:337 overwrites the single SessionAttachment slot on every attach, so with two sinks the exit path at 13515 clears the id from only the last attacher's set. The comments at 6752-6758 and 6955-6961 state outright that attached_ids goes stale after a takeover and a transfer and that extra gates were added because of it. attached_contains has 11 production call sites (9666, 9754, 9834, 9992, 10239, 10387, 10634, 10690, 10861, 10904, remote_input.rs:178). The structural claim holds. I downgrade to partial because the auditor's refutation claim that the id set never needs to differ from sink membership is wrong (see corrections), and the finding concedes there is no live defect.

**Reviewer: corrections**

The id set and sink membership differ by timing today. The sink is installed at the start of attach in Buffering state, but the ids are added only after the whole attach returns (attached_extend at 11512). On remote connections input is driven concurrently with dispatch (6391-6408 and remote_input.rs:178), so input arriving during the attach-buffering window is refused today and would be accepted under a sink-membership check. That is an observable behaviour change the proposal does not list. Spec 017 item #16 also relies on a fresh attached_ids set as the reconnect gate; a sink check gives the same result there, but it shows the set is treated as a deliberate gate, not only a cache.

**Reviewer: assessment of the proposal**

Feasible, and it would let the layered re-validation shrink, but it rewrites the first authorization gate for every session-addressed message from local and remote peers. Risks: the buffering-window difference above; attached_snapshot consumers (disconnect at 6505, clipboard routing at 6923, clear_focused_issues at 6603) become a 256-entry registry scan taking each session's std sink lock under the registry read guard, which is acceptable but must respect lock order; and Participant.attached_ids revocation in the transfer paths (8125-8130, 8929-8932) must be replaced by sink severing in the same commit. This needs a spec and new tests for takeover-displaced and transfer-revoked connections, not a mechanical pass. A cheaper first step is to delete only SessionAttachment (representation 3): its three uses (13515, 8126-8127/8929-8930, the detach clear) can be served by Participant.attached_ids or simply dropped, since stale UUID entries are harmless.

## server-ipc-a-writer-mutex-1: SharedWriter is an async Mutex around a lock-free handle; it makes every send await and forces stashed second handles

- **Lane:** maintainability (vestigial layer / missing Connection type (lenses 3, 7, 8))
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 4/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/ipc_server.rs:174-216 (ClientSink, SharedWriter)`
- `crates/scribe-server/src/ipc_server.rs:257-262 (AttachedSink.writer and .queue)`
- `crates/scribe-server/src/ipc_server.rs:884 (Participant.cwd_queue)`
- `crates/scribe-server/src/ipc_server.rs:5735-5745 (Welcome then cwd_queue)`
- `crates/scribe-server/src/ipc_server.rs:7262-7285 (publish_workspace_names)`
- `crates/scribe-server/src/ipc_server.rs:7539-7576 (send_beads_write_result, send_project_read)`
- `crates/scribe-server/src/ipc_server.rs:12155-12157 (send_message)`
- `crates/scribe-server/src/ipc_server.rs:12538-12544 (try_send_message, action_client_key)`
- `crates/scribe-server/src/ipc_server.rs:16466-16483 (tests holding the mutex)`

**Evidence**

`SharedWriter = Arc<tokio::sync::Mutex<ClientSink>>`. ClientSink wraps OutputSink, an `Arc<OutputQueueShared>`, and every method takes `&self` (191-213). The doc at 186-188 says the mutex is 'the connection's ownership token, not an I/O lock'. It guards no mutable state. try_send_message is `writer.lock().await.0.enqueue(msg)`.

Costs I counted:
- Sending is async. A send cannot happen under a registry guard or std lock, which produces the collect-writers, drop-lock, then-send shape (for example local_window_writers at 4511).
- 27 sites do `writer.lock().await.queue()` to obtain a sync handle first. Three do it explicitly to make a check-then-enqueue atomic (7273, 7546, 7571); the comment at 7262-7263 reads 'The name may change again while acquiring a writer'.
- State is doubled to dodge the await. AttachedSink carries both `writer` (identity only) and `queue`. Participant carries `writer` and a stashed `cwd_queue: Option<OutputSink>`, added 2026-12-21 in commit 59440751. Capability bits moved into atomics (finding 2).
- A connection's identity is a pointer comparison: 38 `Arc::ptr_eq` sites across ipc_server.rs, github_ci.rs and mirror_stream.rs. agent_api keys pending actions by the pointer cast to usize (12542).
- Tests use the pointless lock as a pause hook. At 16466 and 16477 the test holds `writer.lock()` to park handle_beads_issue_write mid-flight, which ties those tests to the lock's existence.

**Why it matters**

Every new server-to-client push must choose between awaiting send_message off-lock, with a possible recheck, or pre-fetching a queue handle. Every new per-connection fact has no single place to live, so it lands on one of ConnState, ClientDispatchContext, Participant, the queue's atomics, or an external pointer-keyed map.

ipc_server.rs has 123 commits since July, and about 68 send call sites follow this pattern.

**What the auditor ruled out**

Searched all server code for a production site that holds the SharedWriter guard to serialize several frames. The only bound guard is 4935, which stores capabilities synchronously. The other `writer.lock()` holders (session_access.rs:77, mobile_control.rs, 9766, 14365) lock the PTY write half, a different type. Checked that the mutex is not needed for identity: `Arc<ClientSink>` gives the same pointer equality. The history (commit b808a40f) shows the mutex predates the output queue, when the writer was the socket half.

**Proposed change**

1. Change the alias to `Arc<ClientSink>` and add a sync `ClientSink::send(&self, &ServerMessage) -> bool`. Keep `async fn send_message` as a thin wrapper so the call sites compile unchanged. Mechanically replace `writer.lock().await.queue()` with `writer.queue()`.
2. Drop AttachedSink.queue and Participant.cwd_queue in favour of the writer. Keep a `welcomed: bool` on Participant if the after-Welcome gate is still wanted.
3. Give ClientSink a `ConnectionId(u64)` allocated at accept. Use it for agent_api action keys and logs instead of pointer-as-usize.
4. Convert hot senders to the sync call opportunistically.

The two tests at 16466 and 16477 need a different pause seam, for example parking on the window_shares write lock they already take.

**Pinned by**

Roughly 115 inline tests plus the ipc_server/tests suite exercise sends through test_shared_writer. Specifically: overflow_resync_preserves_the_final_echo_only_for_the_stalled_sink, agent_activity_transitions_route_to_the_owning_windows_capable_participants, stale_detach_does_not_evict_new_owner (identity semantics). The beads-write test at 16440-16483 must be rewritten.

**Enables / depends on**

Natural home for ConnectionCaps (finding 2). Lets sends happen under sync registry closures (finding 3). Prerequisite for a real Connection type.

**Reviewer: what was re-checked**

Re-read ipc_server.rs:174-216, 256-272, 864-903, 4933-4939, 5735-5745, 5807-5815, 7262-7285, 7535-7576, 12155-12157, 12535-12544, 14955-14985, 16440-16483. ClientSink has one impl block (191-213) and every method takes &self; its only field is OutputSink, an Arc. The doc at 186-188 says the mutex is an ownership token, not an I/O lock. try_send_message is `writer.lock().await.0.enqueue(msg)` (12538-12540). The only production site that binds a SharedWriter guard is 4935 (three sync stores); every other bound `writer.lock().await` in production (session_access.rs:77, mobile_control.rs:275/370/431/579, 9867, 14365) is the PTY write half. cwd_queue exists because publish_cwd_report enqueues under three registry guards and a std sink lock where awaiting the writer mutex is impossible (14966-14985); git log -S confirms it was added in 59440751 on 2026-12-21. Only two tests hold the SharedWriter mutex as a pause hook (16466, 16477); the similar-looking holds in tests/remote_pty.rs, session_input.rs and session_observer.rs are PTY writers. SharedWriter is used only inside scribe-server.

**Reviewer: corrections**

Counts differ slightly: `lock().await.queue()` occurs 28 times crate-wide including tests, about 14 in production (the auditor said 27 sites); Arc::ptr_eq has 36 production sites (31 ipc_server.rs, 3 github_ci.rs, 2 mirror_stream.rs) rather than 38; send_message/try_send_message/send_error have about 86 production call sites rather than 68.

**Reviewer: assessment of the proposal**

Works. Arc<ClientSink> preserves pointer identity, and no code relies on the tokio mutex's FIFO ordering because each critical section is a single enqueue. The alias change plus mechanical `.lock().await.queue()` -> `.queue()` is compiler-checked. Two tests (16466-16483) park on the mutex to pin 'acknowledge after a project switch' and 'never after displacement'; they need a new seam, and send_beads_write_result already takes window_shares.read() (7546), so holding the shares write lock gives the same park point. An even smaller end state is available: make the identity the queue pointer itself (RepairTarget::Overflow already compares `sink.queue.0` at 10597) and drop the ClientSink layer, but keeping the alias limits churn. Steps 2 and 3 (drop AttachedSink.queue and cwd_queue, add a ConnectionId) are sensible follow-ups; cwd_queue's Some-ness is the after-Welcome gate, so it needs the proposed `welcomed` flag.

## server-ipc-a-output-module-1: Output delivery and remote transports are owned-state clusters with no privacy boundary; their invariants are edited from thousands of lines away

- **Lane:** maintainability (god file topic clusters, split by owned state (lens 2))
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/ipc_server.rs:226-553 (SinkState, BufferedFrames, AttachedSink, AttachedSinks)`
- `crates/scribe-server/src/ipc_server.rs:2227-2846 (OutputSink, OutputQueueShared, OutFrame, drain)`
- `crates/scribe-server/src/ipc_server.rs:10549-10625 (RepairBuffer, repair_session)`
- `crates/scribe-server/src/ipc_server.rs:10883-10890 (handle_subscribe reaching into .sinks)`
- `crates/scribe-server/src/ipc_server.rs:6355 (read loop on output.0.failed)`
- `crates/scribe-server/src/ipc_server.rs:4936 (queue().0.binary_output)`
- `crates/scribe-server/src/ipc_server.rs:2848-4580 (remote transports)`
- `crates/scribe-server/src/ipc_server/remote_input.rs:4-10 (imports about 20 parent privates)`

**Evidence**

The file has six child modules (2,243 lines), all feature slices: phone session access, mobile control, CI replay, remote input, and two read-only views. They import the parent's private items. session_access has 28 `super::` references and mobile_control has 27. So the split adds files without hiding state.

The two most invariant-heavy clusters stay in the parent, where any of about 600 functions can touch their fields.

Output delivery, about 1,190 lines: byte and frame accounting, the dirty-session sets, and the rule that a sink leaves Buffering only through finish_attach. Its internals are mutated outside its impls at:
- repair_session, which sets `sink.state = SinkState::Buffering(..)` and `sink.owes_image_replay` directly (10592-10617);
- handle_subscribe, which iterates `.sinks` (10884-10887) and calls the free function deliver_frame;
- 14980, which reads `.sinks`;
- the read loop, which awaits `output.0.failed` (6355, 6406);
- claim_hello_window, which writes `queue().0.binary_output` (4936);
- inline test code, which builds an OutputQueueShared literal (15676).

Remote transports, about 1,880 lines. Other code calls roughly 14 RemoteControl methods plus remote_supervisor. In the other direction the cluster calls serve_connection, session_access::serve, send_message, local_window_writers and reconcile_shares_for_mode_change.

Churn since July (`git log -L`): sinks 9 commits with 3 fixes, queue 9 with 3 fixes, remote 9 with 3 fixes. This is moderate; the fixes include b808a40f-era attach losslessness and 872925f5 backpressure.

**Why it matters**

A change to the overflow or resync policy, or to the sink state machine, has to be checked against every reach-in listed above, because the compiler does not confine them. The December backpressure fixes (872925f5, 27162b8c) each touched queue, sink, read-loop and repair code together. New feature modules also get full access to these internals by default.

**What the auditor ruled out**

This is not a 'file is long' finding. I checked that each cluster has a narrow real interface: all outside uses are enumerated above and fit a handful of methods. lat.md/server.md describes the queue and sink model as one concept, with no stated reason for keeping it inline. Moving code to child modules does not affect the ratchet scripts, which parse client main.rs, input.rs and protocol.rs only. lat.md anchors of the form `ipc_server.rs#Symbol` would need updating, and `lat check` verifies them.

**Proposed change**

Step 1: new `ipc_server/output.rs` taking ClientSink, OutputSink, OutputQueueShared and Inner, OutFrame, the drain, AttachedSinks, AttachedSink, SinkState, BufferedFrames and TermCommit, with private fields. Add the few methods the reach-ins need:
- `AttachedSinks::begin_repair(target) -> RepairBuffer` (absorbs 10591-10603 and 10613-10619)
- `AttachedSinks::deliver_to(&writer, commit, &msg)`
- `OutputSink::closed() -> impl Future`
- `OutputSink::set_binary_output`
Re-export the public aliases from ipc_server so external paths are unchanged.

Step 2: new `ipc_server/remote.rs` taking Transport, SeverRegistry, TransportControl, RemoteControl, RemoteRuntime, the supervisor, the accept loop and the approval gate, importing only serve_connection and the send and share helpers.

Both are move-only plus privacy tightening.

**Pinned by**

buffered_attach_frames; overflowing_attach_buffer_sheds_its_backlog_instead_of_replaying_it; oversized_image_replay_degrades_without_closing_across_attach_cycles; overflow_resync_preserves_the_final_echo_only_for_the_stalled_sink; tests/remote_pty.rs; tests/session_observer.rs. Run `lat check` after updating anchors.

**Enables / depends on**

Removes about 3,000 lines from the 21.8k-line file without widening visibility. Makes findings 2 and 6 local to one module.

**Reviewer: what was re-checked**

Verified the reach-ins by reading them: repair_session writes sink.state and sink.owes_image_replay directly (10592, 10613-10616); handle_subscribe iterates `.sinks` and calls deliver_frame (10883-10889); publish_cwd_report reads `sinks.sinks` (14980); the read loop awaits `output.0.failed` (6355, 6406); claim_hello_window stores `queue().0.binary_output` (4936). The six child modules total 2,243 lines and are feature slices that import parent privates (remote_input.rs:7 imports attached_contains, connection_may_type and others). An outline of 2856-4580 shows a coherent remote cluster: Transport, SeverRegistry, TransportControl, RemoteControl, RemoteRuntime, remote_supervisor, remote_accept_loop, the approval gate and its helpers. The two December backpressure fixes are spread as claimed: 872925f5 has hunks in the 0k, 2k, 4k, 6k, 9k and 10k line ranges of the file, and 27162b8c in 14 different 1k ranges. This is cluster evidence, not a 'file is long' finding. Not tracked in specs 017 or 022.

**Reviewer: corrections**

The privacy tightening has a cost the finding understates. Inline tests in ipc_server.rs reach the same internals: about 11 references to queue accounting fields (queued_pty_bytes, dirty and similar), 20 lock_sinks uses, an OutputQueueShared struct literal at 15676-15680, and SinkState/owes_image_replay access. Those tests must move into the new module's own test module or the fields end up pub(super), which gives much of the boundary back. lat.md has 14 anchors to the symbols that would move (127 anchors into ipc_server.rs in total), all of which `lat check` verifies. Churn on these clusters is moderate (9 commits each since July), so interest is lower than for the session and connection findings.

**Reviewer: assessment of the proposal**

Sound as a move-only change plus visibility tightening; the compiler validates it, and the ratchet scripts do not read server sources. Do output.rs first: it has the invariant-heavy state and the four small methods listed (begin_repair, deliver_to, closed, set_binary_output) cover every reach-in I found. Move the queue and sink unit tests with it. The remote module is lower value because its coupling runs both ways (it calls serve_connection, session_access::serve, local_window_writers and reconcile_shares_for_mode_change); moving it mainly relocates lines. Sequence output.rs after the SharedWriter and capability changes, or the moved code is edited twice.

## server-ipc-a-accept-backoff-1: Local accept loop spins and logs at error level on persistent accept failures; the remote loop already backs off

- **Lane:** stability (error design / hot error loop (lenses 4, 5))
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/ipc_server.rs:2046-2077 (start_ipc_server)`
- `crates/scribe-server/src/ipc_server.rs:4036-4041 (remote_accept_loop, with backoff)`
- `crates/scribe-server/src/session_manager.rs:39 (MAX_SESSIONS = 256)`
- `crates/scribe-server/src/session_manager.rs:397-417 (per-session fds)`

**Evidence**

start_ipc_server's error arm is `Err(e) => { error!("accept error: {e}"); }` and loops straight back to accept (2073-2075).

The sibling remote loop sleeps 20 ms with the comment 'A network listener can surface persistent accept errors (e.g. EMFILE); a brief pause avoids a hot error loop' (4038-4040). That sleep was present from the first remote listener, commit a4afebac. A Unix listener returns EMFILE and ENFILE the same way, and the pending connection stays in the backlog, so accept fails again at once.

Reachability within the server's own caps: each session holds four fds (PTY file, cloned master, resize dup, pidfd; session_manager.rs:397-417) and MAX_SESSIONS is 256, which is 1,024 fds before any sockets or watchers. Nothing in crates/ or dist/ raises RLIMIT_NOFILE or sets LimitNOFILE (grep). The local caps add up to 112 more fds.

**Why it matters**

Trigger: the fd table is exhausted (many sessions, or an fd leak elsewhere) and a client connects. The accept task then busy-loops, emitting one error-level log line per iteration for as long as the condition lasts. That burns a runtime worker and grows the log without bound, at the moment the server is least able to recover. Sessions keep running, but the machine degrades.

**What the auditor ruled out**

Looked for a justification for the asymmetry: none in the comments, spec 017 US5-5 (which rewrote this loop for admission, commit d1984fed) or lat.md/server.md:17. Likelihood is low in normal use, tens of sessions; I rate it accordingly. I did not verify tokio's cooperative-yield behaviour on this path, so the claim is a busy loop with unbounded logging, not a hard runtime starvation.

**Proposed change**

Mirror the remote loop: after logging, `tokio::time::sleep(Duration::from_millis(20)).await`. Better, back off exponentially to about 1 s and log at error level once per distinct errno with a rate-limited counter. Optionally raise the soft RLIMIT_NOFILE to the hard limit at startup, since the session cap alone can reach the default.

**Pinned by**

No existing test. Add a unit test around an extracted `accept_or_backoff` helper with an injected error, asserting the delay. The normal path is covered by func/smoke and concurrent_claims_for_same_window_never_collide.

**Reviewer: what was re-checked**

Re-read ipc_server.rs:2040-2077: the error arm is `error!("accept error: {e}")` with no pause before looping to accept again. The sibling remote loop at 4036-4041 sleeps 20 ms with a comment naming EMFILE and 'a hot error loop'. session_manager.rs:397-417 confirms the per-session fds (PTY file, cloned master, rustix dup for resize, plus the child pidfd) and MAX_SESSIONS is 256 (session_manager.rs:39). grep finds no RLIMIT_NOFILE, setrlimit, LimitNOFILE or NumberOfFiles anywhere in crates/ or dist/. No comment, spec 017 entry or lat.md text justifies the asymmetry. The log does grow during the spin: rotate_log_if_oversized runs only when the file is opened at startup (main.rs:173; scribe-common app.rs:187-197), so the 8 MiB cap does not apply to a running process.

**Reviewer: corrections**

The pidfd is opened through child_watch::open_child_pidfd and is Linux-only, so the count is four fds per session on Linux and three elsewhere. The unbounded-log claim is correct but only within one process lifetime; the next start rotates once. Severity is degradation (one spinning task and log growth), not session loss; existing sessions keep running.

**Reviewer: assessment of the proposal**

The 20 ms sleep mirroring the remote loop is the right fix and touches only the error arm. Per-errno rate limiting and exponential backoff are more than this needs. Reject the optional RLIMIT_NOFILE raise as part of this change: a raised soft limit is inherited by every spawned shell unless reset before exec, and high soft limits break select()-based programs; that needs its own design and a reset in the PTY spawn path. Extracting a small helper so a unit test can inject an accept error is reasonable. Strictly this is a behaviour change, but only on the error path; the success path is byte-identical.

## Examined and found sound

- Framed reads inside select! (establish_client_window 4994-5001, run_client_message_loop 6352-6359): read_message is not cancel-safe, but every competing arm returns and closes the connection, and remote_input::drive never completes on ordinary progress (remote_input.rs:131-148).
- Dispatch cancellation (6401-6414): on sever or writer failure the in-flight dispatch is still awaited to completion, so a workspace transaction is never abandoned mid-commit.
- Lock order across the three registries: every nested acquisition in ipc_server.rs, ci_replay.rs, session_access.rs and mobile_control.rs follows transfer gate, ci_views, live_sessions, window_shares, workspace_manager. No inversion found.
- Deadlock check for finding 3: no path holds a Term guard while acquiring a registry (scripted scan; take_session_replay releases the registry before locking Term).
- OutputQueue overflow policy (2479-2719): droppable lane sheds and marks dirty; Keep lane is bounded by bytes and frames then closes; image replay is pre-budgeted with a degraded fallback; clones happen off-lock. Coherent and documented.
- enqueue_droppable does not notify `failed` when enforce_queue_ceiling closes the queue: unreachable, because a droppable push cannot leave Keep frames over the ceiling after the shed.
- out_frame_bytes returns usize::MAX if ScreenSnapshot encoding fails and the Keep path uses a plain `+=` (2495): only reachable if in-memory rmp encoding fails, which is not a realistic path.
- Notify usage for `notify`, `failed` and `reload`: all producers use notify_one, which stores a permit, so a wake that precedes the waiter is not lost.
- RequestSnapshot from a takeover-displaced connection: repair_session only serves writers still in the session's sink set (10596), which the new controller's attach clears.
- Local admission (1982-2037, 5095-5111): the exchange acquires the new permit before releasing the pending one; transient and client pools are separate by design (spec 017 US5-5).
- Window claim (5946-6072): resolve and register are atomic under one window_shares write lock; logging and sends happen after the guard drops.
- SeverRegistry and register_connection (2896-2948, 3195-3215): both maps mutate under one lock and the enabled flag is re-checked under the same lock the disable path drains under.
- Remote supervisor: tailnet LocalAPI calls carry a 5 s timeout (tailnet.rs:47, 210); stores are only locked inside spawn_blocking; apply is serialized in one task.
- Trusted-store poison handling differs (networks fail closed, devices recover with into_inner): each choice is documented at its site (3460-3462, 3474).
- handle_legacy_client (5800-5827): still the documented path for scribe-cli (lat.md/server.md:17), not a dead shim. Its hazard is covered in finding 4.
- WindowShare.mode and .control encode the same state twice (1012-1016), but they are written in only two places (1036-1041, 11405-11432) with near-zero churn. Not worth a finding.
- LOCAL_PRE_HELLO_TIMEOUT is per read, not a deadline, so a same-UID dialer sending undecodable frames can hold a pending permit: same-UID only and capped at 64. Not material.
- The /proc cwd readlink under registry guards (10868, 11652): dispositioned as a non-goal in spec 017 #53; not re-reported.

## Not covered

- Lines 5382-5600 (transient update, peer and LAN-env handlers) and 7288-7460 (Beads board, detail and graph handlers) were skimmed, not read line by line.
- The PTY reader, attach flow, handoff serialization and workspace-transfer bodies (7800 onward) were read only where needed to verify a finding: handle_config_reloaded, repair_session, handle_subscribe, handle_resize, current_window_size, finalize_workspace_transfer.
- Not audited: lan/identity.rs (whether a keyring prompt can stall the single supervisor task), lan/trust.rs PendingApprovals, session_access.rs and mobile_control.rs internals, and mirror_stream.rs.
- The lock scans were heuristic scripts over `let`-bound and statement-temporary guards. They cover ipc_server.rs production lines and the listed sibling modules, but would miss a guard returned from a helper function.
- No code was compiled or run, per the rubric. The stale cell-size reply in finding 1 and the reload stall in finding 3 are established by reading and exhaustive grep, not by reproduction.
