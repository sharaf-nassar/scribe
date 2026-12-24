# Audit findings: server-ipc-b

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Scope: crates/scribe-server/src/ipc_server.rs 6727-15645 (dispatchers start at 6727, so I read from there) plus child modules.

Dispatch: run_client_message_loop builds a ClientDispatchContext {server, writer, attached_ids, window_id, is_remote} per frame; dispatch_message routes by variant lists into 7 sub-dispatchers (session, workspace, window, clipboard, local-query, mirror, session-control), each re-matching with a wildcard arm. Authorization is spread over classifier fns plus inline is_remote checks.

Session state: LiveSession (~40 fields) lives in LiveSessionRegistry (tokio RwLock<HashMap>). It mixes about 16 Arc handles shared with the reader, 18 metadata fields, and lifecycle (pty guard, exit gate, slot). start_session splits a ManagedSession into LiveSession + PtyReaderState via SharedSessionHandles and PtyReaderInputs. One reader task per session owns the Term feed, image seam, OSC 52 state and filters, and funnels exit through the SessionExitGate CAS (finalize_session_exit).

Input: four writers share pty_write + input_handoff + InputAuthority: local inline (write_legacy_input), remote per-session FIFO (remote_input::Pending), mobile leases (mobile_control), agent API.

Workspace re-homing: TransferWorkspace, TransferTab and MoveWorkspace each run validate, stage env, commit under live→shares→wm guards, then finalize, all under the TransferGate with an idempotency ledger.

Other: ResizePacer and shared-viewport batching, repair_session/RepairBuffer, CI views (ci_replay), GitBranchCache, the metadata pipeline (send_metadata_event → persist_session_metadata), and handoff serialisation.

Lock order observed: transfer gate → live_sessions → ci_views → window_shares → workspace_manager → per-session (handoff → pty_write; images → term).

## server-ipc-b-pty-input-1: Local desktop input and reader replies await the PTY write inline, so one child that stops reading stdin freezes its whole window connection

- **Lane:** stability (4 concurrency & lifecycle (blocking write in dispatch loop; N divergent copies of one transaction))
- **Reviewer verdict:** Confirmed; value 4/5; effort L; regression risk high
- **Auditor scores:** Severity 4/5, Likelihood 3/5, confidence 4/5; effort L; risk medium; behaviour-preserving: no

**Locations**

- crates/scribe-server/src/ipc_server.rs:6391-6415 (run_client_message_loop: only `is_remote` input goes to remote_input::Pending; after loop exit `dispatch.await` is still awaited)
- `crates/scribe-server/src/ipc_server.rs:9760-9786 (write_legacy_input: unbounded write_all under handoff + pty_write locks)`
- `crates/scribe-server/src/ipc_server.rs:9852-9876 (handle_focus_changed: same, inline)`
- `crates/scribe-server/src/ipc_server.rs:14537-14546 (write_term_response)`
- `crates/scribe-server/src/ipc_server.rs:13751-13768 (handle_session_event: reader awaits reply writes inline)`
- `crates/scribe-server/src/ipc_server.rs:12935-12939, 13245-13248, 14356-14372 (other reader-side inline PTY writes)`
- `crates/scribe-server/src/ipc_server.rs:15628-15633 (resolve_window_assignment: a still-registered window is refused to a relaunching client)`
- `crates/scribe-server/src/ipc_server/remote_input.rs:131-148, 172-217 (the per-session lane fix, remote only)`
- `crates/scribe-server/src/ipc_server/mobile_control.rs:577-600 (third variant: 2 s timeout cancels write_all mid-buffer)`
- `crates/scribe-server/src/agent_api/mod.rs:568-588, 642-656 (fourth variant: unbounded)`

**Evidence**

The PTY input transaction (handoff barrier → pty_write lock → authority/generation recheck → write) is implemented five times with different bounds: local key/paste (no bound, no exit cancel), local focus (no bound), remote lanes (poll-based, share recheck, exit cancel), mobile (2 s / 4 s timeouts that can cut a bracketed paste before ESC[201~, reported as Uncertain), agent API (no bound). The reader task additionally writes DA/DSR/colour/OSC 52/focus replies inline at 7 call sites. Commit 872925f5 (2026-12-21, 'keep remote desktops responsive under backpressure') moved remote input onto per-session lanes; lat.md/server.md 'Remote input scheduling' says 'A stalled PTY does not block other panes' — for remote connections only. The same lat.md 'Flow Control' section records the earlier output-side version of this class ('Feature 013 interposed the queue on remote connections only; local ... kept writing inline. That left the whole class open on the loopback side'). The input side now has the same asymmetry.

**Why it matters**

Trigger: a local pane whose foreground program is not reading stdin (long build, `sleep`, a dev server, a hung ssh) receives more input than the kernel PTY input buffers hold (a few KiB), e.g. a multi-line paste. write_all parks in write_legacy_input. The connection's single dispatch future is parked, so no further frame from that window is processed: other tabs get no input, Resize and CloseSession are not handled, and Ctrl+C cannot be delivered. If the user kills the client, the loop exits but `dispatch.await` (6413) still waits, detach never runs, the window stays registered, and a relaunched client is assigned a different window (15630-15632). The pane's sessions are unreachable until the child exits. Separately, a reader that needs pty_write for a query reply while an input writer is parked stops reading output; child blocked on output plus server blocked on input is the classic PTY deadlock. Cancellation is only observed in the read select, so close falls back to the 2 s detach.

**What the auditor ruled out**

Checked lat.md/server.md (Flow Control, Remote input scheduling): the guarantee is stated for remote only, with no rationale for keeping local inline. docs/solutions/runtime-errors/remote-window-stalls-under-backpressure.md covers remote only. tests/remote_pty.rs has 7 blocked-writer cases, all through remote_loop; no local twin. specs/017 and .beads/interactions.jsonl have no entry for write_legacy_input or write_term_response. The comment at 9771 ('Yield the PTY lock between chunks so terminal-query replies keep flowing') shows awareness of lock sharing but not of a write that never completes. AsyncPtyFd is O_NONBLOCK + AsyncFd (scribe-pty/src/async_fd.rs), so write_all genuinely awaits writability. The kernel buffer threshold is from memory of n_tty/pty behaviour, not measured here.

**Proposed change**

1) New child module ipc_server/pty_input.rs with `SessionInput { exit, writer, handoff, authority, term }` (today's LegacyInputHandles) and one `write_transaction(bytes, Gate::Desktop{generation} | Gate::Lease{..})` holding the single protocol. 2) Route local Key/Paste/Focus through remote_input::Pending (rename to input_lanes): drop `is_remote &&` at 6391, enable the `inputs.drive()` arm for local, and make a lane write error log-and-drop for local instead of disconnect. 3) Reader replies go through a bounded per-session mpsc to a small `pty_reply_writer` task (generalising the existing spawn_empty_pty_reply at 14117), using try_send from the reader so it never awaits pty_write. 4) Move mobile_control::input/refresh_focus, agent WriteInput and handle_focus_changed onto SessionInput.

**Pinned by**

Existing: ipc_server/tests/remote_pty.rs (blocked_paste_keeps_focus_keys_and_probes_moving_in_other_panes, sever_finishes_only_the_started_paste_without_replaying_a_prefix, blocked_input_overflow_disconnects_without_writing_queued_keys), tests/session_input.rs (desktop_input_from_before_a_control_cycle_is_fenced_at_the_pty, queued_clipboard_reply_rechecks_control_after_the_writer_lock). Needed: a local-loop twin of the blocked-paste test, and a reader test where pty_write is held while a DA1 query arrives and output must keep draining.

**Enables / depends on**

Lets session_access::reclaim_desktop and mobile_control::decide_desktop drop their 'Session input is busy; retry' timeouts. Easier after server-ipc-b-session-handles-3.

**Reviewer: what was re-checked**

Re-read the whole path. ipc_server.rs:6391 routes only `is_remote && remote_input::is_input` to lanes; local input goes through `dispatch_message` in the select at 6403-6409, and after any exit arm `dispatch.await` (6413) is still awaited, so a parked PTY write blocks detach. write_legacy_input (9760-9786) holds the handoff barrier for the whole paste and pty_write for each chunk, with an unbounded `write_all` and no exit-gate select. handle_focus_changed (9866-9870) does the same inline. Reader-side inline writes are exactly 7: 12938, 13246, 13754, 13762, 13767, 14176, 14349 (write_term_response 14537-14546 and write_clipboard_reply 14356-14372 both lock pty_write then write_all); only spawn_empty_pty_reply (14117-14126) is off-task. remote_input.rs:105-148 and 172-244 are the per-session lanes with exit cancel and share/generation recheck. mobile_control.rs:589 bounds the write with a 2 s timeout inside a 4 s outer timeout and reports Uncertain; agent_api/mod.rs:577-588 and 642-656 are unbounded. resolve_window_assignment (15628-15633) gives a relaunching client a different window while the old one is still registered. lat.md/server.md:2030-2034 states the guarantee for remote only, and 2012 records the same local/remote asymmetry on the output side as a past bug class. Nothing in specs/017, specs/022 or .beads/interactions.jsonl tracks it; docs/solutions/runtime-errors/remote-window-stalls-under-backpressure.md covers remote only. No comment or doc gives a reason to keep local inline.

**Reviewer: corrections**

(1) Threshold: on Linux a PTY master write blocks once the n_tty read buffer (4096 bytes) plus the pty flip-buffer limit (about 8 KiB) are full, so roughly 12 KiB rather than 'a few KiB'. This is from memory of the kernel, not measured, and macOS differs. A normal multi-line paste will not trigger it; a paste above about 12 KiB into a pane whose foreground program is not reading will. (2) The write does unblock when every slave fd closes (EIO), so the stall is bounded by the child's lifetime, as the auditor says. (3) There is a sixth variant the auditor did not list: mobile_control::refresh_focus (mobile_control.rs:271-294), bounded by INPUT_DEADLINE. (4) The remote lane mechanism is two days old (872925f5, 2026-12-21), which matters for the proposal's risk.

**Reviewer: assessment of the proposal**

Direction is right but the four steps are not equally safe. Step 1 (extract one write transaction) is fine. Step 2 has undecided policy: `Pending::drive` returns on any io error and the loop then disconnects (remote_input.rs:135-138), and `admit` overflow at 1024 frames / 8 MiB also disconnects (6396-6398). For a local window neither is acceptable as-is, and the alternative to overflow (stop reading the socket) reintroduces the stall, so local needs an explicit drop-or-refuse rule. Lanes also reorder input relative to non-input frames (a Resize or CloseSession can overtake queued keys); that was accepted for remote and would now apply to every user. Step 3 (bounded reply queue with try_send) silently drops DA/DSR/OSC replies when full and must keep the image-reply-before-DA1 order noted at 12933-12934; a single FIFO does that. Step 4 changes mobile's Uncertain reporting and the agent API error path. Smaller change with most of the payoff: do step 2 alone after the remote lanes have had some bake time, plus an exit-gate select around the local write so close and child exit cancel it. That removes the whole-window freeze and the stuck detach; the reader-reply deadlock is much rarer and can follow.

## server-ipc-b-dispatch-policy-2: ClientMessage routing and authorization are default-allow: 7 wildcard dispatcher arms, 7 classifier fns and about 9 inline is_remote checks, with no exhaustive table

- **Lane:** maintainability (1 change amplification / 3 invariants in conventions)
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 5/5, confidence 4/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- crates/scribe-server/src/ipc_server.rs:6744-6838 (dispatch_message: routing lists; catch-all `other => dispatch_session_control_message`)
- crates/scribe-server/src/ipc_server.rs:6739, 6848, 6876, 6892, 7107, 7166, 7796 (wildcard `other => debug!` arms)
- `crates/scribe-server/src/ipc_server.rs:6240-6253 (requires_window_control)`
- crates/scribe-server/src/ipc_server.rs:6279-6309 (share_connection_may_type; `_ => Local` at 6305)
- crates/scribe-server/src/ipc_server.rs:6997-7028 (session_message_is_authorized; `_ => return true`)
- `crates/scribe-server/src/ipc_server.rs:7714-7725 (is_app_lifecycle_request)`
- `crates/scribe-server/src/ipc_server.rs:5116-5154 (needs_established_window, is_transient_first_frame)`
- `crates/scribe-server/src/ipc_server/remote_input.rs:33-40 (is_input)`
- `crates/scribe-server/src/ipc_server.rs:6860-6939 (clipboard answers gated only by attached_ids)`
- `crates/scribe-server/src/ipc_server.rs:12496-12513 (AgentPromptResponse is is_remote-gated; the clipboard twin is not)`
- `crates/scribe-server/src/ipc_server.rs:7980, 8036, 8303, 8329, 8431 (fake 'probe' ClientMessage built to ask share_connection_may_type)`

**Evidence**

About 62 variants. A new variant compiles with zero server edits: it falls through dispatch_message's catch-all into dispatch_session_control_message and is dropped at debug level, and for authorization it inherits `false` from requires_window_control and `true` from session_message_is_authorized, i.e. allowed from any participant including remote. Remote gating is decided ad hoc at 6747, 6828, 6907, 7629, 7722, 9014, 10947, 11274, 12501. Receipts: 04f52aa2 (2026-12-21, fix) added is_app_lifecycle_request because a remote peer could send QuitAll/TriggerUpdate/DismissUpdate, five months after remote control shipped in a4afebac (2026-07-22). Spec 029 had to retrofit session_owned_by_window onto 6 variants. The four dispatchers have 21+13+9+9 commits (xray); protocol.rs and ipc_server.rs co-changed 25 times (coupling.txt). Current inconsistencies of the same class: ClipboardPromptResponse/ClipboardBridgeReadReply are accepted from any attached connection (PromptId is a process-wide counter, 1912) while AgentPromptResponse is local-only; EnvPreflight (host keystore probe), CheckForUpdates, ListReleases and ConfigReloaded are reachable from a remote peer.

**Why it matters**

Each new ClientMessage needs the author to remember the routing list and up to 7 predicates; forgetting any of them is silent because every default is permissive or a debug-level drop. Each new audience rule (remote, displaced controller, phone, shared participant) must be re-applied by hand to every existing variant. Transfer/move validation fabricates a dummy message just to reach the `_ => Local` arm, so authorization is keyed on message identity rather than a named audience.

**What the auditor ruled out**

Read the comments: dispatch_local_query_message says it was split 'to keep [the] match under Clippy's cognitive-complexity budget', so the two-level shape is lint-driven, not a design choice. The forward_clipboard_command_to_window comment ('a stale or rogue reply is harmless') predates sharing (feature 015). A FreeForAll remote participant can already type, so the clipboard gap is an inconsistency rather than a privilege escalation; I cite it as evidence of drift, not as a vulnerability. 13 pre-Hello-only variants legitimately land in the debug wildcard post-Hello. lat.md has no per-message audience table. Not found in specs/017 or .beads.

**Proposed change**

New child module ipc_server/message_policy.rs: `enum Route { Session, Workspace, Window, ClipboardAnswer, LanApproval, LocalQuery, Mirror, SessionControl, PreHelloOnly }`, `enum Audience { AnyParticipant, WindowControl, LocalOnly, LocalOwner }`, and `fn message_policy(&ClientMessage) -> MessagePolicy` as one exhaustive match with no `_` arm. dispatch_message calls it, enforces the audience once, then matches on Route. requires_window_control, is_app_lifecycle_request, needs_established_window, is_transient_first_frame and remote_input::is_input become queries over the table; the transfer/move 'probe' messages become `Audience::LocalOwner` checks. Step 1 reproduces today's gates exactly. Step 2 (separate, behaviour-changing) decides the audience for clipboard answers, EnvPreflight, update checks and ConfigReloaded. No protocol.rs change, so the ratchets are unaffected.

**Pinned by**

Existing: workspace_transfer_requires_window_control (ipc_server.rs:20544), the is_app_lifecycle_request / is_transient_first_frame assertions added in 04f52aa2, tests/remote_pty.rs displaced_writer_cannot_start_input_after_the_pty_becomes_writable. Needed: a table test that builds one sample of every variant and snapshots (Route, Audience), so a new variant fails compilation in message_policy and the snapshot.

**Enables / depends on**

Prerequisite for moving the sub-dispatchers into child modules by route; makes the step-2 audience decisions reviewable in one place.

**Reviewer: what was re-checked**

Counted 62 ClientMessage variants in protocol.rs:895-1378. dispatch_message (6744-6838) names 48 of them across eight groups and sends everything else to dispatch_session_control_message, whose wildcard (6739) logs at debug. The seven wildcard arms are real: 6739, 6848, 6876, 6892, 7107, 7166, 7796. The seven classifiers are real and all default-permissive or default-false: requires_window_control (6240-6253, matches!), share_connection_may_type (`_ => Local` at 6305), session_message_is_authorized (`_ => return true` at 7008), is_app_lifecycle_request (7714-7719), needs_established_window (5116-5124), is_transient_first_frame (5133-5154), remote_input::is_input (33-40). Inline is_remote gates at 6747, 6828, 6907, 7629, 7722, 9014/9016, 10947, 11274, 12501. The receipt holds: 04f52aa2 (2026-12-21) added the lifecycle gate with tests at 15961-15971, five months after a4afebac (2026-07-22) shipped remote control. The fabricated probe messages are at 7980, 8036, 8303-8308, 8329-8334 and 8431. xray shows dispatch_message at 21 commits and the sub-dispatchers at 13/9/9. No per-message audience table exists in lat.md, and nothing in specs/017, specs/022 or .beads tracks this.

**Reviewer: corrections**

(1) Pre-Hello-only variants that fall to the debug wildcard number 14, not 13 (62 minus 48). (2) The clipboard-answer evidence is weak: a remote controller legitimately answers the OSC 52 prompt for the window it controls, and the reader matches request_id (6914-6918), so this looks like design rather than drift. AgentPromptResponse is local-only because the agent API is a local capability. (3) Several of the nine is_remote checks are data-dependent, not variant-level: 6747 strips env_envelope_id, 9014 depends on accepts_remote_session, 10947 hides launch_id, 7629 depends on share mode and owner. A variant table cannot absorb those; only about four (6828, 6907, 7722, 12501) would move. (4) `Audience::LocalOwner` is wrong for the transfer probes: under SingleController, share_connection_may_type returns is_controlled_by (6285), so a remote sole controller passes that gate and is then limited by the capability bit. (5) 'A new variant is allowed from remote' is true only once someone writes a handler arm; with no arm it is dropped.

**Reviewer: assessment of the proposal**

Workable, but 'step 1 reproduces today's gates exactly' is harder than stated. share_connection_may_type is a three-way function of mode, variant class and participant identity with four FreeForAll classes (6290-6305), so a four-value Audience enum cannot reproduce it without more variants or keeping that function. Folding needs_established_window and is_transient_first_frame into the same table mixes axes: they describe first-frame handling and must mirror establish_local_first_frame's arms (doc at 5126-5132), not post-Hello routing. A 62-arm match must be grouped with `|` to stay under the 80-line lint, which is fine. No protocol.rs edit, so the ratchet scripts are unaffected. Smaller change with most of the payoff: (a) replace `other =>` in dispatch_message with the explicit session-control list plus an explicit pre-Hello-only list, so a new variant is a compile error; (b) add one exhaustive `remote_may_send(&ClientMessage) -> bool` applied once at the top when context.is_remote, absorbing 6828, 6907, 7722 and 12501's remote half; (c) give the probes a named helper instead of a dummy message. Part (a) alone is behaviour-preserving and compiler-checked. The full table needs the per-variant snapshot test written first against today's functions, because existing tests do not pin every variant, mode and identity combination.

## server-ipc-b-session-handles-3: One new per-session shared handle costs about 8 edits: LiveSession, SharedSessionHandles, PtyReaderInputs and PtyReaderState hand-copy the same Arcs, plus 6 more projection bundles

- **Lane:** maintainability (2 god type / 7 pass-through layers)
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk low
- **Auditor scores:** Interest 4/5, Exposure 5/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/ipc_server.rs:1624-1756 (LiveSession: ~16 shared handles + ~18 metadata fields + lifecycle)`
- `crates/scribe-server/src/ipc_server.rs:1376-1483 (PtyReaderState)`
- `crates/scribe-server/src/ipc_server.rs:9209-9261 (SharedSessionHandles)`
- `crates/scribe-server/src/ipc_server.rs:9269-9338 (start_session: two #[rustfmt::skip] literals)`
- `crates/scribe-server/src/ipc_server.rs:9366-9388, 9450-9499 (PtyReaderInputs moved 1:1 into PtyReaderState)`
- `crates/scribe-server/src/ipc_server.rs:9684-9731 (LegacyInputHandles)`
- `crates/scribe-server/src/ipc_server.rs:1761-1798 (SessionExitHandles, AttachSessionData, TerminalGridTarget)`
- `crates/scribe-server/src/ipc_server.rs:10576-10588 (repair_session tuple), 12423-12433 (AgentSessionTarget literal), 15164-15214 (StagedHandoffSession)`
- `crates/scribe-server/src/ipc_server/mobile_control.rs:22-50 (Target)`
- `crates/scribe-server/src/ipc_server/session_access.rs:64-73 (reclaim tuple)`
- `crates/scribe-server/src/ipc_server.rs:1342-1357 (SessionRuntimeContext and MetadataRuntime: the same 4 fields)`

**Evidence**

Tracing `has_focus`: SharedSessionHandles field (9229) and ctor (9257), LiveSession field (1719) and literal (9305), PtyReaderInputs field (9387) and literal (9333), PtyReaderState field (1472) and literal (9491) = 8 sites, plus mobile_control::Target (46) and the test fixture. `git log -L` on start_session lists about 40 commits (30 since July per xray, the hottest fn in the file); struct LiveSession 14; test fixture live_session_with_sink 13; PtyReaderInputs 7. A prior attempt, 06c6bf9a 'refactor: extract shared session handles from start_session' (2026-07-30), added SharedSessionHandles but kept the copies, and start_session has been edited in about 13 commits since. agent_api/mod.rs and ipc_server.rs co-changed 14 times. Related clump: the server registries are spelled as IpcServerState, ConnState, ClientDispatchContext, SessionRuntimeContext, MetadataRuntime and SessionExitContext, and tuple-packed parameters dodge too_many_arguments at 9641, 7468, 7566, 8780.

**Why it matters**

Every feature that adds per-session shared state (focus, image sharing, input authority, search cache, exit gate each did) must edit start_session's two unformatted struct literals and 3-4 struct definitions, then each consumer builds its own subset bundle by hand. A missed copy is a compile error at best; a second `Arc::default()` instead of a clone silently creates unshared state.

**What the auditor ruled out**

The comments on SharedSessionHandles and PtyReaderInputs say they exist to keep start_session 'a wiring step' under the 80-line lint, which is lint pressure rather than an ownership design. LiveSession's handle fields are private on purpose (comment at 12460-12462), so the fix must not widen visibility; a child-module struct with pub(super) fields keeps that. The context structs individually have low churn (2-7 commits), so I did not make them a separate finding.

**Proposed change**

Introduce `#[derive(Clone)] struct SessionHandles { pty_write, input_authority, input_handoff, term, term_commit, terminal_images, image_sharing, search_cache, client_writer, attachment, exit_gate, has_focus, preserve_ai_scrollback, scrollback_lines, resize_fd }` in a child module ipc_server/session_handles.rs, built once by `SessionHandles::new(pty_write, term, initial_attachment)`. LiveSession gets `handles: SessionHandles`; PtyReaderState gets `handles: SessionHandles` plus reader-only state. Delete SharedSessionHandles and PtyReaderInputs. LegacyInputHandles, mobile_control::Target, SessionExitHandles, TerminalGridTarget and the repair/reclaim tuples become `session.handles.clone()` or small `impl SessionHandles` views. Order: (1) add the struct and embed in LiveSession with accessors, (2) switch PtyReaderState, (3) collapse the bundles one per commit. Optional last step: replace PtyReaderState's four registry Arcs and MetadataRuntime/SessionRuntimeContext with one `SessionRuntime` clone.

**Pinned by**

The existing inline suite built on live_session_with_sink (ipc_server.rs:17783) and ipc_server/tests/{session_input,remote_pty,session_observer,session_graphics}.rs exercise every bundle; handoff_tests.rs covers activate_pending_sessions. No new characterization test needed.

**Enables / depends on**

Makes server-ipc-b-pty-input-1 step 4 mechanical, and lets the PTY reader (12649-14600) move to a child module without a 21-field handoff struct.

**Reviewer: what was re-checked**

Traced has_focus myself: SharedSessionHandles field 9229 and ctor 9257, LiveSession literal 9305 (field near 1719), PtyReaderInputs field 9387 and literal 9333, PtyReaderState literal 9491 (field near 1472). That is 8 sites, plus mobile_control::Target (mobile_control.rs:31, 46). start_session (9269-9338) has two `#[rustfmt::skip]` literals at 9277 and 9287, and PtyReaderInputs (9366-9388) is moved field by field into PtyReaderState at 9455-9496. The doc comments at 9202-9208 and 9363-9365 say both structs exist to keep start_session a wiring step, which is lint pressure. Projection bundles verified: LegacyInputHandles 9684-9731, SessionExitHandles/AttachSessionData/TerminalGridTarget 1761-1838, mobile Target 22-50, the reclaim tuple at session_access.rs:64-73, StagedHandoffSession 15164-15170. SessionRuntimeContext and MetadataRuntime (1341-1357) hold the same four references. Receipts hold: xray lists start_session at 30 commits (top of the file), LiveSession 14, live_session_with_sink 13; 06c6bf9a (2026-07-30) is the earlier partial extraction, and `git log -L` shows 17 commits touching start_session's range since. Not tracked in specs or .beads.

**Reviewer: corrections**

The counts are right. Two framing corrections. (1) The narrow bundles are partly deliberate: the comment at 9827 says only cloned handles leave the registry, and 1758-1760 says SessionExitHandles exists so the finalizer can run after the session value is gone. They are least-authority views, not just copies. (2) AttachSessionData and mobile_control::Target carry metadata (workspace_id, shell_name, ai_state_revision, target_dims), so they cannot become `handles.clone()`. input_authority and input_handoff are created only in the LiveSession literal (9290), so the reader does not hold them today.

**Reviewer: assessment of the proposal**

Steps 1 and 2 (one SessionHandles struct embedded in LiveSession and PtyReaderState, deleting SharedSessionHandles and PtyReaderInputs) are behaviour-preserving and compiler-checked, and deliver nearly all the payoff: a new handle becomes one field and one constructor line. clipboard_command_tx must stay out of the shared struct (the auditor's list already excludes it), or the reader would hold its own sender and the channel would never close. The reader gaining input_authority, input_handoff and resize_fd is benign because it already owns the master read half. Step 3 should not be done wholesale. The child-exit watcher (9521-9566) outlives the registry entry and today holds only exit_gate, client_writer and attachment; handing it a full clone would keep pty_write and resize_fd (the master fd) alive until the child exits, which changes hangup timing for sessions closed without a PtyGuard. Keep SessionExitHandles, AttachSessionData and Target as narrow views built from `&SessionHandles`. Expect merge-conflict cost: this is the hottest function in a file with 123 commits since July, and the test literals around 17783 need the same edit. My safely_automatable=true applies to steps 1 and 2 only.

## server-ipc-b-rehome-4: Three workspace re-home transactions hand-copy the per-session commit, and the copies have diverged: TransferTab never revokes a mobile input lease

- **Lane:** maintainability (1 duplicated shared decision (copies that must change together))
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 4/5; effort M; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/ipc_server.rs:8028-8088 (commit_workspace_transfer; revoke at 8076-8080)`
- `crates/scribe-server/src/ipc_server.rs:8320-8393 (commit_tab_transfer; loop 8380-8391 has no revoke)`
- `crates/scribe-server/src/ipc_server.rs:8776-8815 (commit_cross_window_move; revoke at 8793-8797)`
- `crates/scribe-server/src/ipc_server.rs:8115-8182 (finalize_workspace_transfer, shared by both transfers; after_control_change at 8170-8172)`
- `crates/scribe-server/src/ipc_server.rs:8834-8949 (finalize_workspace_move + cleanup_workspace_move_routes; comment 8900-8901 'The commit revoked mobile control on every moved session')`
- `crates/scribe-server/src/ipc_server.rs:7954-7989 vs 8276-8318 (validate_*_request)`
- `crates/scribe-server/src/ipc_server.rs:7882-7900 vs 8204-8228 (run_*)`
- `crates/scribe-server/src/ipc_server.rs:7991-8026 vs 8619-8658 (stage_*_env)`
- `crates/scribe-server/src/ipc_server.rs:8669-8681 (transfer_viewers, re-inlined at 8061-8071 and 8368-8378)`
- `crates/scribe-server/src/ipc_server.rs:9698-9715 (prepare_legacy_input drops desktop input while a lease holds)`

**Evidence**

dups.txt lists 4 production clone pairs inside this region (7922-7941==8240, 7956-7970==8279, 8061-8075==8368, 8129-8147==8932). History shows the divergence: commit_tab_transfer was added in 99435b1e as a copy of commit_workspace_transfer; fe1d8559 (Android session client), which has 99435b1e as an ancestor, then added `input_authority.revoke()` to commit_workspace_transfer and commit_cross_window_move but not to commit_tab_transfer. The shared finalizer still calls mobile_control::after_control_change for every moved session, which only restores geometry once the lease is gone. Result for a tab torn into a new window while a phone holds its lease: the lease survives, prepare_legacy_input rejects desktop keystrokes (authority.permits(None) is false) until the phone's next status poll notices the scope change (mobile_control.rs:93-99) or the 15 s LEASE_DURATION lapses, and the phone's geometry override stays on the new window's pane meanwhile. Also divergent: pending-resize discard is conditional in the transfers (8081-8083, 8386-8388) and unconditional in the move (8831).

**Why it matters**

Any new per-session duty on re-home (the next ones are already visible: lease revoke, resize discard, env_window_id, workspace_id re-file, attachment sweep, scheduler drop) must be added to three commit loops and two finalizers. The one time this happened, one copy was missed.

**What the auditor ruled out**

lat.md/server.md:654 says TransferTab 'shar[es] TransferWorkspace's gate, idempotency ledger, env staging, severance, and finalizer' and states no intent to keep the lease. No comment in commit_tab_transfer explains the omission. No test covers a lease across TransferTab (tests/session_input.rs:633 covers only a raw assign_session_to_window scope move). The comment at 8817-8825 justifies the unconditional resize discard for moves; for transfers into a fresh window all sinks are severed, so that difference is behaviourally equivalent today. c01e728a ('dedupe workspace leaf and transfer sink traversals') already deduped part of this, which shows the maintainers treat the copies as one thing. The user impact of the missing revoke is inferred from code, not reproduced.

**Proposed change**

Add `fn rehome_session(session: &mut LiveSession, to: Rehome { window: WindowId, workspace: Option<WorkspaceId> }, leaving: impl Iterator<Item=&TransferViewer>) -> SessionAttachment` holding env_window_id, workspace_id, revoke, sever + discard, and call it from all three commit loops (this adds the missing revoke to TransferTab). Use transfer_viewers() in both transfer commits. Fold validate_workspace_transfer_request/validate_tab_transfer_request and the two commit pre-check blocks into `fn authorize_new_window_transfer(share, writer, capability_ok: bool, target)`. Have finalize_workspace_transfer call cleanup_workspace_move_routes instead of its own copy at 8125-8150. Keep the three wm.* calls and the commit points where they are so lock order stays auditable.

**Pinned by**

Existing: workspace_transfer_requires_window_control, workspace_transfer_env_stage_failure_refuses_restore_safe_and_retries (20576), workspace_transfer_rebroadcasts_active_leases_to_the_destination (21665), transfer_tab_claim_window_lists_the_minted_workspace (20880), and the crates/scribe-test workspace_transfer daemon suite. Needed: one test that a held mobile lease is revoked by TransferTab (mirror of the phone fixture in tests/session_input.rs).

**Enables / depends on**

A single home for future re-home duties; no prerequisites.

**Reviewer: what was re-checked**

commit_workspace_transfer revokes the input authority at 8076-8080 and commit_cross_window_move at 8793-8797; commit_tab_transfer's loop (8380-8391) sets env_window_id and workspace_id, severs sinks, and never revokes. History confirms it is an omission: `git show fe1d8559^` already contains commit_tab_transfer, and fe1d8559 is the only commit that added `.revoke();` to this file, in the other two functions only. Both transfers share finalize_workspace_transfer, which calls mobile_control::after_control_change per moved session (8170-8172); that only restores geometry via take_geometry_restore (mobile_control.rs:252-269), which needs the lease gone. The lease is clearly meant to die on a window change: status() disconnects when the eligible window differs from held.window (mobile_control.rs:93-99). Until then prepare_legacy_input rejects desktop keys because permits(None) is false while a lease is live (9709; session_control.rs:134-141). The duplication is real: validate_* 7954-7989 vs 8276-8318, the capability/control/collision pre-checks 8041-8058 vs 8339-8356, the viewer map 8061-8071 and 8368-8378 vs transfer_viewers 8669-8681, and the finalizer body 8125-8150 vs cleanup_workspace_move_routes 8928-8948. lat.md/server.md:654 says TransferTab shares TransferWorkspace's severance and finalizer and states no intent to keep a lease. No test covers a lease across TransferTab, and nothing tracks it in specs or .beads.

**Reviewer: corrections**

(1) Author dates are inverted (99435b1e is dated 2026-10-30, fe1d8559 2026-10-21), but `git merge-base --is-ancestor` confirms 99435b1e is an ancestor of fe1d8559, so the auditor's ordering is correct. (2) The impact is short-lived and inferred, not reproduced: it clears at the phone's next status poll or after the 15 s LEASE_DURATION. Severity is low; the point is that the copies have already diverged once. (3) There is a fourth per-session duty placement the auditor did not list: commit_workspace_move re-files workspace_id after commit_cross_window_move for MoveTab (8738-8744), and commit_tab_subtree_move (8748-8767) deliberately neither revokes nor severs because a same-window move keeps live routes. A shared helper must not be applied there.

**Reviewer: assessment of the proposal**

Sound and small. `rehome_session` should take the resize-discard rule as a parameter, because the move's unconditional discard is justified at 8817-8825 and the transfers' conditional one is equivalent only while the target window is fresh. Having finalize_workspace_transfer call cleanup_workspace_move_routes is a pure dedupe; the bodies match line for line. Using transfer_viewers in both transfer commits is also pure. Folding the two validate functions works if the capability check and the workspace-manager validation stay as caller-supplied pieces, since they differ (workspace_transfer vs tab_transfer bits, validate_workspace_transfer vs validate_tab_transfer). Keep the three lock acquisitions and the wm.* commit calls in place, as the auditor says. The dedupe parts are behaviour-preserving and covered by the existing transfer tests (20544, 20576, 20880, 21665); adding the revoke to TransferTab is a deliberate behaviour change and needs the new lease test, so it should be its own commit.

## server-ipc-b-session-defaults-5: Session start reads config.toml from disk three times through a different loader than the reload path, so the scrollback clamp is skipped and unit tests inherit the developer's machine state

- **Lane:** maintainability (1 duplicated source of truth / 8 test-suite drag (ambient state in production paths))
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 5/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/ipc_server.rs:9572-9577 (load_shared_scrollback_state)`
- `crates/scribe-server/src/ipc_server.rs:9594-9596 (load_clipboard_policy_snapshot)`
- crates/scribe-server/src/ipc_server.rs:11840-11858 (load_preserve_ai_scrollback_setting, load_scrollback_lines_setting: raw scribe_common::config::load_config(), fallbacks `true` and `10_000`)
- `crates/scribe-server/src/ipc_server.rs:9244, 9477 (callers inside start_session / spawn_pty_reader)`
- `crates/scribe-server/src/config.rs:80-91 (project_config clamps scrollback to MAX_SCROLLBACK_LINES = 100_000)`
- `crates/scribe-server/src/ipc_server.rs:11629-11645, 11742-11747 (reload stores the clamped, projected values)`
- `crates/scribe-server/src/ipc_server.rs:13412-13421 (trim_term_scrollback_inner sets the Term history cap from the per-session value)`
- `crates/scribe-server/src/ipc_server.rs:7810-7841 (#[cfg(test)] thread-local fault hook inside stage_env_rebind)`
- `crates/scribe-server/src/env_store/store.rs:210-232 and crates/scribe-server/src/env_store/keystore.rs:208-216 (delete_envelope → keyring::Entry, reached from transfer/close paths)`

**Evidence**

Three synchronous read + TOML parse calls per session start on an async worker, bypassing both crate::config::load_config (the server's clamped projection) and scribe_common's cached config_snapshot(). Verified divergence: with terminal.scrollback_lines above 100_000, SessionManager builds the Term with the clamped value (main.rs:200-201) but the session's scrollback_lines atomic gets the raw value, and the first suppressed AI ED 3 runs `grid.update_history(max_rows)` with it, lifting the history cap past the documented memory clamp until the next ConfigReloaded. Defaults are restated as literals (true, 10_000) next to the config structs' own defaults. Receipt for the test side: docs/solutions/environment/server-tests-read-the-live-user-config.md (2026-08-28): main went red with no commit because live_session_with_sink goes through this path; the fix (05cc12b) pinned only preserve_ai_scrollback in the fixture, leaving scrollback_lines and clipboard policy ambient. Same class, one layer over: the transfer tests that give sessions a launch id (e.g. 20577) run finalize_workspace_transfer → delete_envelope → keystore::delete_dek against the real state dir and OS keyring; there is no mock credential builder anywhere under crates/, and the only seam is a thread-local that fakes one staging failure.

**Why it matters**

Any new per-session config-derived value needs a new ad hoc loader plus a matching line in handle_config_reloaded, with validation written twice. Any test that builds a session through production wiring silently depends on ~/.config/scribe/config.toml and, for transfers and closes, on the desktop keyring.

**What the auditor ruled out**

Checked for a rationale for reading disk at session start: none. The loader comments only describe fallbacks, and handle_config_reloaded's own comment (11782-11783) warns that 'a second disk read here could disagree'. Confirmed scribe_common::config::load_config does not clamp scrollback (config.rs:2317-2327 clamps appearance only). The solution doc's rule ('any new helper that builds a live session must pin the config-derived state') is a convention, not enforcement. I did not run the tests, so the keyring reach is from reading the call chain; keyring is built with default-features=false and platform features (Cargo.toml:73).

**Proposed change**

Add `pub struct SessionDefaults { preserve_ai_scrollback: bool, scrollback_lines: usize, clipboard_policy: ClipboardPolicyConfig }` with `From<&crate::config::ScribeConfig>`, held on IpcServerState as `session_defaults: Arc<std::sync::RwLock<SessionDefaults>>`, written at startup (main.rs, next to SessionManager::with_scrollback) and in handle_config_reloaded next to set_scrollback_lines. Pass a copy through SessionRuntimeContext into start_session/spawn_pty_reader. Delete load_shared_scrollback_state, load_preserve_ai_scrollback_setting, load_scrollback_lines_setting, load_clipboard_policy_snapshot. Tests pass explicit defaults and the fixture's pin line goes away. Optional step 2: move stage/delete envelope calls behind methods on the existing server.env_store (EnvStoreState) with an in-memory backend for tests, deleting the TRANSFER_ENV_* thread-locals.

**Pinned by**

Existing: suppressed_ai_ed3_forwards_filtered_output_without_scroll_bottom and the ED 3 tests around ipc_server.rs:18650, the config.rs project_config tests, workspace_transfer_env_stage_failure_refuses_restore_safe_and_retries. Needed: one test that a session started with scrollback above the cap trims to the clamped value. Behaviour changes are the clamp fix and that a new session uses the last applied config rather than the file's instantaneous content.

**Enables / depends on**

Removes three blocking fs reads from start_session and makes server tests hermetic for config.

**Reviewer: what was re-checked**

SharedSessionHandles::new calls load_shared_scrollback_state (9244 → 9572-9577), which calls load_preserve_ai_scrollback_setting and load_scrollback_lines_setting (11840-11858); spawn_pty_reader calls load_clipboard_policy_snapshot (9477 → 9594-9596). Each calls scribe_common::config::load_config, an uncached read_to_string plus toml parse (scribe-common/src/config.rs:2294-2320) that clamps only `appearance`. The server's own loader clamps scrollback to MAX_SCROLLBACK_LINES = 100_000 (scribe-server/src/config.rs:11, 80-91), and both startup (main.rs:199-201) and reload (11641-11642, 11744) use that clamped value. So a session's scrollback_lines atomic starts with the raw value, and its one reader (13375) feeds it to trim_term_scrollback_inner's `grid.update_history(max_rows)` (13412-13421). Fallbacks are literals `true` and `10_000`. The test receipt is exact: docs/solutions/environment/server-tests-read-the-live-user-config.md describes main going red from this path, and the fixture still pins only preserve_ai_scrollback (17847-17852). The keyring reach is real by reading: finalize_workspace_transfer → store::delete_envelope (store.rs:210-232) → keystore::delete_dek → keyring::Entry on the blocking pool (keystore.rs:208-216), with the only seam being the cfg(test) thread-local at 7810-7834. Not tracked in specs/017, specs/022 or .beads.

**Reviewer: corrections**

(1) The clamp bypass is narrow: it needs terminal.scrollback_lines above 100_000 and an AI session that reaches a suppressed ED 3 trim, and it lasts until the next ConfigReloaded. It is a correctness receipt for the duplicated loader, not a significant memory risk. (2) The keyring path cannot fail a test: delete_dek errors are logged and swallowed (store.rs:221-231). It is a hermeticity cost only, and I verified it by reading, as the auditor did. (3) 'Blocking read on an async worker' is true but small (one config file, three times per session start).

**Reviewer: assessment of the proposal**

Would work, but there is a smaller route. SessionManager already holds the clamped scrollback and is updated on reload (`session_manager.set_scrollback_lines`, 11642), it already carries shell-integration state as atomics, and it is already a parameter of activate_pending_sessions and the CreateSession path. Put the three defaults on SessionManager, stamp them onto ManagedSession, and read them in start_session's existing destructure (9278-9283). That avoids a new IpcServerState field (three literals: main.rs:489, ipc_server.rs:19677, tests/ci_delivery.rs:22) and avoids changing the public activate_pending_sessions signature that handoff_tests calls many times. Either way, write the defaults in handle_config_reloaded next to set_scrollback_lines so there is one writer. Behaviour changes are the clamp and that a new session uses the last applied config instead of the file's current content; the second is consistent with every other setting. The optional env-store backend step is a separate, larger change and should not ride along.

## server-ipc-b-git-walk-6: The .git/HEAD walk runs synchronously on Tokio workers with no bound and no negative caching, so a session whose cwd is on a hung network mount blocks ListSessions on every reconnect

- **Lane:** stability (4 blocking call on async worker)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 4/5, Likelihood 2/5, confidence 3/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/ipc_server.rs:14617-14637 (detect_git_branch: std::fs::read_to_string up to 50 parent dirs)`
- `crates/scribe-server/src/ipc_server.rs:14704-14722 (resolve_session_git_branch, called from send_metadata_event on the PTY reader / hook task at 15066)`
- `crates/scribe-server/src/ipc_server.rs:14733-14752 (resolve_pending_git_branches, inline at 14739)`
- `crates/scribe-server/src/ipc_server.rs:10974-10992 (handle_list_sessions awaits it before building SessionList)`
- `crates/scribe-server/src/ipc_server.rs:14997-15008 (observe_git_repository: the same file already uses spawn_blocking for the neighbouring git call)`

**Evidence**

Both call sites invoke blocking filesystem reads directly inside async fns. The cache (GitBranchCache, 5 s TTL) is only written after the walk returns, so a read that never returns is never cached and each later ListSessions repeats it. handle_list_sessions is on the client connect path (scribe-client main.rs:18100) and is re-run for every viewer by finalize_workspace_transfer/finalize_workspace_move. The runtime is multi-thread (scribe-server main.rs:126), so each stuck call parks one worker permanently.

**Why it matters**

A pane cd'd into an sshfs/NFS/autofs directory whose transport later dies (laptop resume is the common case): the client reconnects and sends ListSessions, cache TTL has expired, read_to_string blocks in the kernel, that connection's handler never sends SessionList and the window never loads. Each relaunch or retry parks another worker; after worker_threads attempts the whole server stops serving every window. The same happens on the reader task when an attached session reports a new cwd on such a mount.

**What the auditor ruled out**

specs/017 items 54-57 addressed this walk for cost (per-session cache, resolve after dropping registry guards) and were closed; none addressed blocking or unbounded duration, so this is a residual, not a re-report. Item 53's 'spawn_blocking would cost more than it saves' disposition is about the /proc readlink, which cannot hang, not this walk. The 7edd2fb9 fix ('cache git branch per session cwd and skip detached') confirms the area has been tuned only for throughput. Likelihood is limited to dead network/FUSE mounts; I did not reproduce it.

**Proposed change**

Add `async fn detect_git_branch_bounded(cwd: PathBuf) -> Option<String>` wrapping `tokio::time::timeout(GIT_BRANCH_WALK_TIMEOUT, tokio::task::spawn_blocking(move || detect_git_branch(&cwd)))`. On timeout or join error, store `None` in the GitBranchCache for that cwd so the TTL also bounds retries. Use it at 14717 and, per distinct cwd, at 14739. The stuck thread then sits in the blocking pool instead of a worker.

**Pinned by**

Existing GitBranchCache/ListSessions tests in the inline module (the branch-resolution cases next to handle_list_sessions) pin the healthy path. Needed: a unit test with an injected slow resolver asserting ListSessions still answers within the bound and caches the miss.

**Reviewer: what was re-checked**

detect_git_branch (14617-14637) does synchronous std::fs::read_to_string for up to 50 parent directories. It is called inline from two async fns: resolve_session_git_branch (14717), reached from the reader/hook path at 15066, and resolve_pending_git_branches (14739), awaited by handle_list_sessions (10982-10985) before it builds the SessionList. GitBranchCache.store runs only after the walk returns (14718-14720, 14746-14748), so a read that never returns caches nothing and each later request repeats it. The same file already uses spawn_blocking for the neighbouring Git call (observe_git_repository, 14997-15008), whose doc comment says 'without blocking a Tokio worker'. The runtime is multi-thread (main.rs:126-129). specs/017 items 54-57 (spec.md:178-181, 306-318) fixed cost only: caching, skipping detached sessions, and resolving after dropping guards. Item 53's 'spawn_blocking would cost more than it saves' (spec.md:58-59) is about the /proc readlink, not this walk. So this is a residual, not a re-report, and nothing in .beads tracks it.

**Reviewer: corrections**

(1) Likelihood is narrower than 'sshfs/NFS/autofs after resume': it needs a mount where open() hangs rather than errors, typically a hard NFS mount or an sshfs without keepalives; many dead FUSE mounts return ENOTCONN or EIO quickly, which this code handles. Likelihood 2 is fair. (2) 'behavior_preserving: true' is slightly off: on timeout the client briefly gets no branch label. (3) Shutdown is not at risk from a stuck blocking thread because main uses `runtime.shutdown_timeout` (main.rs:146).

**Reviewer: assessment of the proposal**

spawn_blocking plus timeout is the right minimal fix and matches local precedent. One flaw: caching None with the existing 5 s TTL still starts a new blocking thread on every retry after expiry, and each one stays stuck. Tokio's blocking pool is capped (512 by default), and replay builds (attach_flow.rs:383) share it, so a long-lived dead mount could eventually starve them. Add in-flight dedupe: keep an 'unresolved walk outstanding for this cwd' marker in GitBranchCache (or a longer negative TTL after a timeout) so at most one stuck thread exists per directory. resolve_session_git_branch can store per session as today; the ListSessions path already dedupes by cwd (14737-14740) and should spawn once per distinct cwd. The healthy path is unchanged and covered by the existing branch-cache tests; the timeout path needs a unit test with an injected slow resolver, which is a plain cargo test.

## server-ipc-b-legacy-snapshot-7: The v4 handoff-snapshot fallback is unreachable for every accepted payload version (6..=8) but still costs a global registry write lock on every replay build

- **Lane:** maintainability (9 dead weight / legacy path whose sunset passed)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 3/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/attach_flow.rs:365-376 (take_session_replay: live_sessions.write() only to take_handoff_snapshot)`
- `crates/scribe-server/src/attach_flow.rs:383-397 (legacy_snapshot branch), 285-291 (has_handoff_snapshot resize skip)`
- `crates/scribe-server/src/ipc_server.rs:1709-1711, 1784, 1836, 1841-1843 (LiveSession.handoff_snapshot, has_handoff_snapshot, take_handoff_snapshot)`
- crates/scribe-server/src/ipc_server.rs:15185 (`snapshot: None`), 15250-15252 (comment promising a legacy fallback the sender never populates)
- `crates/scribe-server/src/session_manager.rs:772-790 (apply_handoff_content returns handoff_session.snapshot)`
- `crates/scribe-server/src/handoff.rs:108-114, 144-148 (accepted versions: 8, 7, and 6)`
- `crates/scribe-server/src/handoff_tests.rs:428-455 (v4_legacy_handoff_snapshot_is_restored_durably)`
- `crates/scribe-server/src/ipc_server.rs:10610-10611, 10421-10423 (repair_session calls it; 'the client pairs every Resize with a RequestSnapshot')`

**Evidence**

Senders have emitted `snapshot: None` since the v5 replay landed (5cb21fc7, 2026-04-18); the v6 sender at 536890e0 has only `snapshot: None`. handoff_version_accepted admits 6, 7 and 8 only. Therefore handoff_session.snapshot is None for every payload a current server will restore, LiveSession.handoff_snapshot is always None, and the branch at attach_flow.rs:384-397 and the resize skip at 286 never run. What still runs is the `live_sessions.write().await` at 372, taken for every attach, every RequestSnapshot (one per client Resize), every post-resize repair and every overflow repair, on the registry that keystrokes (prepare_legacy_input) and every metadata persist also write-lock. The comment at 15250 claims a build_session_replay failure falls back to 'the legacy snapshot field', which the same function leaves None.

**Why it matters**

Four struct fields, one accessor, a branch and a test keep a dead compatibility path alive and thread a LiveSessionRegistry parameter into take_session_replay, so every snapshot path serialises through the global write lock. Anyone changing attach/replay must reason about a first-attach mode that cannot occur.

**What the auditor ruled out**

Checked that state_dump recovery uses the same serializer and version gate (lat.md/server.md:1080), so it cannot carry a snapshot either. Checked that the fallback at session_manager.rs:783-789 (decompress failure) also yields None for v6+ senders. The HandoffSession.snapshot wire field itself must stay for payload-shape compatibility with N-1 peers, so I am not proposing a wire change. I could not inspect released v6/v7 binaries beyond git history.

**Proposed change**

Delete ManagedSession.handoff_snapshot, LiveSession.handoff_snapshot, take_handoff_snapshot, AttachSessionData/AttachEntry.has_handoff_snapshot and the legacy branch; drop the `live_sessions` parameter from take_session_replay (callers at ipc_server.rs:10611 and attach_flow). Make apply_handoff_content return () and log when no replay is present. Keep `HandoffSession.snapshot: Option<_>` as an always-None wire field with a comment. Correct the comment at 15250. Replace the v4 test with one asserting a replay-less payload restores a blank session.

**Pinned by**

handoff_tests.rs v5/v6 restore tests (the assertions around 499-503 that handoff_snapshot is None), attach_flow.rs inline tests, repair/overflow tests in tests/session_observer.rs.

**Enables / depends on**

Shrinks the session field set ahead of server-ipc-b-session-handles-3.

**Reviewer: what was re-checked**

take_session_replay (attach_flow.rs:365-404) takes `live_sessions.write().await` at 372 on every call solely to run take_handoff_snapshot, then runs the legacy branch at 384-397 only if that returned Some. Production never produces Some: stage_for_handoff writes `snapshot: None` (ipc_server.rs:15185), and `git grep` at 5cb21fc7 (v5, 2026-04-18), 536890e0 and 031a4c45 shows every sender since v5 doing the same. Receivers gate on handoff_version_accepted at handoff.rs:859 and state_dump.rs:246, which admits only 8, 7 and 6 (handoff.rs:144-148). apply_handoff_content (session_manager.rs:772-790) returns handoff_session.snapshot on a missing or undecodable replay, which is therefore None for every accepted payload. So LiveSession.handoff_snapshot (1711), has_handoff_snapshot (1784, 1836; attach_flow.rs:62, 82, 286) and the legacy branch are dead in production. Callers of take_session_replay: attach_flow.rs:322 and ipc_server.rs:10611. Two stale comments confirm the drift: attach_flow.rs:350-353 claims the common v5 case 'does not need to touch the registry at all', but the write lock is unconditional; ipc_server.rs:15250-15252 promises a legacy-snapshot fallback the same function leaves None. Not tracked in specs or .beads.

**Reviewer: corrections**

(1) The write lock is brief (a map lookup and Option::take, no await inside), so the cost is contention on the global registry and a threaded parameter, not a long hold. Value is modest. (2) The test fixture make_handoff_state (handoff_tests.rs:145-162) sets `snapshot: Some(dummy_snapshot(..))` and is used at 13 call sites, but only v4_legacy_handoff_snapshot_is_restored_durably (428-486) asserts on the restored content. The others keep compiling because the wire field stays. (3) lat.md/server.md:255 documents the v4 pre-replay resize skip and must be updated, then `lat check` run.

**Reviewer: assessment of the proposal**

Works as proposed. Keeping `HandoffSession.snapshot` as an always-None wire field is required for payload shape compatibility with N-1 peers, and the auditor already keeps it. After the removal, tests built on make_handoff_state will take the normal pre-replay resize path on attach instead of skipping it; that is the production path, but it is the one place a test could change behaviour, so run handoff_tests and the attach_flow inline tests. Replace the v4 test with one asserting that a replay-less payload restores a blank Term and logs. Dropping the live_sessions parameter from take_session_replay removes a registry write from every attach, RequestSnapshot and repair. No ratchet script reads these files.

## server-ipc-b-reload-guard-8: handle_config_reloaded holds the live-session registry read guard across every session's Term lock await, against the documented registry rule

- **Lane:** stability (4 guard held across .await / 3 invariant in a comment)
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Severity 2/5, Likelihood 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/ipc_server.rs:11646-11671 (registry read guard lifetime in handle_config_reloaded)`
- crates/scribe-server/src/ipc_server.rs:11735-11759 (apply_reload_to_sessions: `session.term.lock().await` per session at 11743)
- crates/scribe-server/src/ipc_server.rs:645-654 (LiveSessionRegistry doc: 'hold neither across an `.await`')
- `crates/scribe-server/src/ipc_server.rs:15224-15232 (serialize_live_for_handoff: stages handles then releases, with the reason spelled out)`
- `crates/scribe-server/src/attach_flow.rs:378-404 (Term guard held across a spawn_blocking replay build)`
- `crates/scribe-server/src/ipc_server.rs:9704 (prepare_legacy_input takes registry write per keystroke)`

**Evidence**

The rule is stated in the type's doc comment and in lat.md/server.md:211, and serialize_live_for_handoff was restructured around it ('or every attach/create/close stalls for the whole snapshot walk'). handle_config_reloaded does the opposite: it takes `live_sessions.read()`, then awaits workspace_manager.write(), then awaits each session's Term mutex in a loop before dropping the guard. A Term mutex can be held for a whole snapshot + compress in take_session_replay's blocking task. Tokio's RwLock queues fairly, so the first registry writer that arrives (any keystroke via prepare_legacy_input, any resize, any metadata persist) waits behind the reload, and every later reader waits behind that writer. Past fix of the same class: 49cd57d6 'fix: harden state persistence and registry lock discipline'.

**Why it matters**

A settings change while any pane is building a replay (attach, resize repair, overflow repair) stalls input and metadata for all sessions in all windows for the duration of that build, multiplied by the number of busy sessions the loop has to wait on. I found no path that holds a Term lock while awaiting the registry, so this is a bounded stall, not a deadlock; the guard discipline is what keeps it that way and nothing enforces it.

**What the auditor ruled out**

Looked for an inverse ordering (Term or image seam held while awaiting live_sessions) in resize_term, repair_session, take_session_replay, the reader ingress, mobile_control and session_access; none found. The other nested holds in scope (commit_*, publish_cwd_report, handle_subscribe, handle_list_sessions) only nest the documented registry → shares → workspace-manager order and await nothing else. ConfigReloaded is user-triggered and infrequent, hence the low likelihood. Not listed in specs/017.

**Proposed change**

In handle_config_reloaded, collect `Vec<(SessionId, Arc<Mutex<Term>>, Arc<AtomicUsize>, Arc<AtomicBool>, UnboundedSender<ClipboardCommand>)>` plus the cwd/child_pid pairs under the read guard, drop it, then run the workspace seeding and apply_reload_to_sessions over the staged handles (same shape as LiveSession::stage_for_handoff). Change apply_reload_to_sessions to take the staged slice.

**Pinned by**

Existing config-reload tests in the inline module (clipboard policy refresh and image master switch cases call handle_config_reloaded / apply_image_master_switch). Needed: a test that holds one session's Term lock, starts a reload, and asserts a registry write still completes.

**Enables / depends on**

Trivial after server-ipc-b-session-handles-3 (stage `handles.clone()`).

**Reviewer: what was re-checked**

handle_config_reloaded takes `live_sessions.read().await` at 11646 and drops it at 11671. In between it awaits `workspace_manager.write()` (11649) and calls apply_reload_to_sessions (11669), which awaits `session.term.lock()` for every session (11743). The rule it breaks is written on the type (645-653: 'hold neither across an `.await`') and in lat.md/server.md's lock-order paragraph, which cites detach_sessions and serialize_live_for_handoff as the two walks that stage under the guard and await after it. serialize_live_for_handoff's comment (15224-15229) names the exact hazard. A Term mutex can be held for a whole blocking-pool replay build (attach_flow.rs:378-400), and prepare_legacy_input takes the registry write lock per keystroke (9704), so with Tokio's fair RwLock a queued writer blocks later readers too. I ran a heuristic scan of the production region for a Term guard bound to a variable and then an await on the registry before it is dropped; it found none, which agrees with the auditor's 'bounded stall, not a deadlock'. Not listed in specs/017 or .beads.

**Reviewer: corrections**

(1) The rule is not literally honoured elsewhere either: commit_workspace_transfer (8037-8039) and handle_list_sessions (10970-10971) await the shares and workspace-manager locks while holding the registry guard. Those follow the documented order and await nothing else. What sets this site apart is awaiting a per-session Term mutex under the guard. (2) The stall is small: tens of milliseconds per session that is mid-replay, only during a user-triggered reload. Severity and likelihood of 2 are right. (3) attach_flow.rs:378-404 holds the Term guard across spawn_blocking, but not the registry guard, so it is the other half of the stall, not a second violation.

**Reviewer: assessment of the proposal**

Sound and small. Only the Term lock needs to move out: seed_session_project and apply_image_master_switch are synchronous under the guard and can stay. Stage `(SessionId, Arc<Mutex<Term>>, Arc<AtomicUsize>, Arc<AtomicBool>, clipboard sender)` under the read guard, drop it, then loop. Capture sessions.len() and the github_ci cwds before the drop, as the code already does. A session created between staging and applying misses this loop's set_options, but it was built by the SessionManager after set_scrollback_lines (11642), so it already has the new scrollback; check that build_term_config's other options also reach new sessions through the manager. The lock-scope narrowing is behaviour-preserving and covered by the existing reload tests. The proposed test (hold one Term lock, start a reload, assert a registry write completes) is a plain cargo test.

## Examined and found sound

- PTY reader select! (ipc_server.rs:12724-12762): every arm is cancel-safe (AsyncFd read, mpsc recv wrapper that parks on close, sleep_until, watch-backed cancel) and all work happens after an arm wins, so no byte or wakeup is lost. The only issue is the inline PTY writes after the select (finding 1).
- run_client_message_loop select (6352-6359): the framed read is raced only against arms that end the loop, and inputs.drive() never completes on ordinary progress (remote_input.rs:131-147), so a partially read frame is never abandoned.
- session_access::next_request (session_access.rs:314-339): the pinned read future is kept across the lease-expiry branch, so no frame boundary is lost.
- Close protocol (handle_close_session, handle_close_window, finalize_session_exit, shutdown_pty_readers): take → release → cancel → bounded join → CAS funnel, with no guard held across the join. It matches session_exit.rs and lat.md/server.md:209.
- Lock order live_sessions → ci_views → window_shares → workspace_manager: I checked every nested acquisition in scope (commit_*, publish_cwd_report, handle_list_sessions, handle_subscribe, apply_authoritative_grid, ci_replay, mobile_control::eligible, notify_desktop_window, finalize_session_exit) and found no inversion.
- 'Legacy' in LegacyInputHandles / permits_legacy means non-lease (desktop or agent) input authority, not a compatibility shim; it is a naming matter only. The real sunset candidate is the v4 handoff snapshot (finding 7).
- ResizePacer and the shared-viewport batch (1533-1601, 10279-10332): the state machine lives in a type with documented transitions, and the detached timer tasks self-cancel through the registry lookup and discard_pending.
- GitBranchCache (14646-14700): sound design (interior mutability under a read guard, Hit(None) kept distinct from Miss); only the blocking walk is a problem (finding 6).
- Workspace transfer gate and idempotency ledger (run_workspace_transfer, run_workspace_move): `dispatch.await` after loop exit deliberately prevents abandoning a commit midway; this is correct for transactions and only harmful for inline PTY writes.
- The 5 scattered #[cfg(test)] items: AiProcessState import (32) plus ai_state_uses_ed3_filter (9598) is a trivial wrapper used by two tests; test_shared_writer (594) is a fixture constructor; the claim_window shim (6148) is a tests-only adapter; the TRANSFER_ENV_* thread-locals (7810-7834) are the only hook inside a production fn and are compiled out of release. None is worth a standalone change; the env hook goes away with finding 5 step 2.
- codex_task_label duplicated beside task_label in SessionInfo and HandoffSession (11007, 15191): a wire-compat mirror for older peers; I could not establish that its sunset has passed, so left alone.
- handle_dispatch_action, handle_transient_dispatch_action and run_agent_action (11925-12112) resolve a target window three ways, but with different error contracts and low churn; not a co-changing duplicate.
- ClientDispatchContext and sibling context structs (ConnState, SessionRuntimeContext, MetadataRuntime, SessionExitContext): a real data clump with tuple-packed parameters, but each struct has only 2-7 commits, so it is folded into finding 3 as an optional step.

## Not covered

Read only where a finding needed it: ipc_server.rs lines 1-6726 (WindowShare, output queue and drain, handshake and claim paths, handle_legacy_client), so no verdict on those.

Outlined but not read line by line: session_layout.rs, session_project.rs, ci_replay.rs.

Partially read: the OSC 52 prompt/burst state machine (13833-14330) and the image publish/replay functions (12555-13195).

Not audited: the inline test module (15645-21787) and ipc_server/tests/*.rs, beyond locating tests that pin findings.

Observed but not verified or reported: send_metadata_event does read-merge, persist and fan-out in three separate critical sections (14760-14772, 14821-14901, 15073-15076), which could let the reader task and hook_ingress interleave AiState updates. I did not read hook_ingress to confirm.

Not measured: the kernel PTY buffer threshold in finding 1 is from memory of n_tty/pty behaviour. Nothing was executed (read-only, no cargo), so every failure scenario is derived from code and git history, not reproduced.
