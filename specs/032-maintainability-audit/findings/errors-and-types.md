# Audit findings: errors-and-types

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Error/type lens across crates/ (production code; no cargo run). ERROR TYPES: 27 thiserror types exist (ScribeError in common; FrameError/WireError/LanTlsError/ClientError in remote-core; ControlError, StoreError, KeystoreError, TailnetError, trust/identity errors in server; SinkError, StateError, FocusTransportError in client). Result<_,String> signatures: client 117 (settings/apply.rs 28, server_lifecycle.rs 24, settings/server_action.rs 19, main.rs 19, smart_selection_editor 7, hook_setup 7, singleton 6, window 4, remote_connection 2, remote_dial 1), server 41 (beads_board.rs 20, updater/macos_install.rs 18, updater 2, main 1), common 19 (all macos_launchd.rs), cli 1, others 0. Nearly all are terminal 'reason for log/UI' strings; exactly one production site branches on error text across the wire (beads_panel.rs:1562). WIRE ERRORS: one generic ServerMessage::Error{message} with 26 server emitters and no request identity. WILDCARDS on ClientMessage/ServerMessage: ~53 catch-all arms (server ipc_server.rs 16 on ClientMessage + 3 on ServerMessage, remote_input 2, mirror_stream 1; client main.rs 14, settings/server_action 7, lan_dial 2, ipc_bridge 1; common 3; cli 4). Client ServerMessage coverage is ratcheted by perl text-parsers; server ClientMessage routing/authorization is not. STATE: state machines are mostly real enums (OutboundAdmission, SessionInputState, TearRequest, WindowLifecycle); 131 structs have >=3 bool/Option fields, 5 have >=3 bools (client Shared 8, ReaderCtx 7). Request/response correlation for the oldest lifecycle messages is by FIFO order held in three client queues. IDS: SessionId/WorkspaceId/WindowId are Uuid newtypes via define_id! (5 raw as_uuid escapes), PaneId(u32), PromptId(u64); launch_id/env_envelope_id is a raw String (40 fields). SWALLOWS: 11 `let _ =`, 45 `.ok();`, ~67 drop(result), 121 `if let Ok(` (>=93 are mutex locks).

## create-correlation-fifo-1: Id-less CreateSession/CreateWorkspace plus an uncorrelated ServerMessage::Error leave three client FIFOs permanently skewed after one refused create

- **Lane:** stability (3 invariants in convention / 5 error design (request correlation))
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Severity 4/5, Likelihood 2/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-common/src/protocol.rs:918 (ClientMessage::CreateSession, no request id)`
- `crates/scribe-common/src/protocol.rs:957 (ClientMessage::CreateWorkspace, unit variant)`
- `crates/scribe-common/src/protocol.rs:1545 (ServerMessage::Error { message })`
- `crates/scribe-server/src/ipc_server.rs:9007-9060 (handle_create_session: send_error at 9017, 9037, 9050, 9058, no SessionCreated)`
- `crates/scribe-server/src/ipc_server.rs:12637 (send_error; 23 call sites + 3 direct Error constructions)`
- `crates/scribe-client/src/ipc_bridge.rs:1290-1295 (PendingCreates), 1533-1559 (enqueue_create_session), 1573-1589 (claim_pending_create, invalidate_pending_create_origin)`
- `crates/scribe-client/src/ipc_bridge.rs:1228-1250 (ActionCompletion, no failure report on drop)`
- `crates/scribe-client/src/main.rs:20639-20642 (on_server_error)`
- `crates/scribe-client/src/main.rs:21522-21572 (open_created_tab)`
- `crates/scribe-client/src/main.rs:1696-1701 (RestoreRuntime.requested) and 7062-7082 (sync_launch_binding pops it for any unbound live session)`
- `crates/scribe-client/src/pane_shell.rs:378-420 (apply_workspace_info / adopt_pending_workspace)`
- `crates/scribe-client/src/main.rs:22154-22211 (assert_rejected_create_origin test: 'skewed FIFO')`

**Evidence**

The client matches each CreateSession to its answer purely by order, in three separate queues: IpcSink.pending_creates (Tab/Pane kind + agent ActionCompletion + launch origin), RestoreRuntime.requested (the LaunchBinding a cold restart relaunches from) and PaneShell.pending_workspaces (CreateWorkspace -> WorkspaceInfo). When the server refuses a create it sends only the generic Error string (4 paths in handle_create_session: remote target check, ScribeError from create_session incl. SessionLimitReached at MAX_SESSIONS=256 and PtySpawnFailed, 'workspace moved during session creation', 'session vanished'). on_server_error cannot tell which request failed, so it only latches origin_uncertain and sets a status string; no queue entry is removed. The same Error variant is emitted for 22 unrelated situations (paste too large, snapshot denied, dispatch-action failures, Beads detail failure at ipc_server.rs:7399), so the client could not safely pop on Error even if it wanted to. Receipts: 4 commits on this correlation (7e2335be, f58fe9b2, c92efbf4, eb74e7df); docs/solutions/runtime-errors/rejected-ai-create-contaminates-shell-origin.md states 'FIFO ordering does not prove that every request received an acknowledgement' and 'this incident does not claim to repair the existing pane/tab completion correlation protocol'; lat.md/client.md:273 records 'Delivery and pane/tab completions remain unchanged'. Newer protocol families already carry ids (AgentRequest.request_id, PromptId, LanApprovalDecision.request_id, ActionCompleted.correlation_id) - only the oldest lifecycle messages do not.

**Why it matters**

Trigger: one refused create on a local connection (session cap, PTY/fd exhaustion, or a workspace transfer racing a create). The stale front entry stays for the life of the IpcSink (only reset_remote_outbox clears it, and only for remote streams). Every later SessionCreated that is not already in the strip then claims the previous request's entry: (a) a pane split's answer is claimed as PendingCreate::Tab and becomes a strip tab while the split pane stays empty - the exact bug class of f58fe9b2; (b) an agent-driven create that failed never reports action_failed (docs/agent-api.md promises it) and the next unrelated create reports Completed with someone else's created_session_id inside the 1-minute AGENT_ACTION_COMPLETION_TIMEOUT; (c) sync_launch_binding hands the failed launch's binding (launch_id / AI resume intent) to the next new session, so the restore snapshot relaunches the wrong thing. The refusal itself reaches only a WARN log (set_status is unrendered by design, lat.md/client.md:4591), so the skew is silent. Maintenance side: every feature that hangs data off a create (origin, completion, binding, pending pane) has to add another parallel queue and re-derive the ordering argument.

**What the auditor ruled out**

Read the docs/solutions entry, lat.md/client.md:175, 273, 511-521, 697, 713 and the regression tests: the FIFO rule is documented as sound only when every request is answered, and the remaining misalignment is explicitly acknowledged, not designed. Checked that nothing clears pending_creates on a local reconnect (only reset_remote_outbox). Checked the wire is named-map msgpack (framing.rs:60 to_vec_named) with #[serde(default)] additive fields as the established pattern (SessionCreated.ai_launch_origin was added that way), so an id can be added without breaking the frozen local IPC. Grepped .beads/interactions.jsonl and specs/017: not tracked. Not verified by execution (cargo forbidden); the failure path is derived from reading the code and the existing test that names the skew.

**Proposed change**

Additive, capability-gated correlation. (1) protocol.rs: add `#[serde(default)] request_id: Option<u64>` to ClientMessage::CreateSession and to ServerMessage::SessionCreated; add a new additive `ServerMessage::CreateSessionFailed { request_id: u64, reason: String }` (older clients ignore unknown variants only if gated, so send it only when Hello advertised `create_correlation: true`; otherwise keep today's Error). Echo the capability in Welcome. (2) Server: thread request_id through CreateSessionRequest into announce_created_session and replace the 4 send_error calls in handle_create_session with one `refuse_create(context, request_id, reason)`. (3) Client: replace PendingCreates.requests VecDeque with `PendingCreates { next_id: u64, by_id: HashMap<u64, PendingCreateEntry>, legacy_fifo: VecDeque<..> }` where PendingCreateEntry owns {kind, completion, origin, binding: LaunchBinding}; claim by id when the server negotiated the capability, FIFO fallback otherwise. Move the LaunchBinding into that entry and delete RestoreRuntime.requested (hand the binding to the view keyed by SessionId on claim). On CreateSessionFailed remove the entry, report AgentActionOutcome::Failed through its ActionCompletion, and retire the pending pane. (4) Same treatment for CreateWorkspace -> WorkspaceInfo as a follow-up. Step order: protocol + server echo first (harmless to old clients), then client map, then delete the second queue.

**Pinned by**

Existing: ipc_bridge.rs tests around 2609-2691 and 2959-2997 (pending_create_origin_tracks_replay_values_and_rolls_back etc.), main.rs dispatch_server_message_rejected_ai_then_plain_ctrl_z_stays_native / rejected_plain_then_ai_origin_stays_unknown, serve_connection_lost_create_ack*. New characterization tests needed first: (1) refused Pane create followed by a Tab create must not file the tab as a pane; (2) refused action-create reports Failed and a later create does not complete the old correlation id; (3) sync_launch_binding after a refused create binds the next session to its own launch_id.

**Enables / depends on**

Lets ServerMessage::Error stop doubling as the create-failure signal; unblocks deleting origin_uncertain latching and the 'FIFO is sound only during replay' caveats; prerequisite for surfacing create refusals in UI.

**Reviewer: what was re-checked**

Re-read every cited site. protocol.rs:918-953 CreateSession has no request id; 957 CreateWorkspace is a unit variant; 1519-1526 SessionCreated echoes nothing; 1545 Error{message}. ipc_server.rs:9009-9060 handle_create_session has four send_error-and-return paths with no SessionCreated. Client: ipc_bridge.rs:1290-1295 PendingCreates is a VecDeque popped only by claim_pending_create (1573-1579); the only clear is reset_remote_outbox (1382-1389), called only from remote_connection.rs:160,193. main.rs:20639-20642 on_server_error only latches origin_uncertain. main.rs:21536-21537 open_created_tab pops the front for any SessionCreated not already in the strip, so a stale Pane/Tab entry is claimed by the next answer. main.rs:7071 sync_launch_binding pops RestoreRuntime.requested for any unbound live session. Extra skew source the auditor missed: main.rs:7251-7253 dispatch_replay_launch pushes the binding before sink.create_session and does not pop it on Err (and 8175-8177 likewise), while ipc_bridge.rs:1553-1555 does roll back its own queue. Intent check: docs/solutions/runtime-errors/rejected-ai-create-contaminates-shell-origin.md explicitly says the incident 'does not claim to repair the existing pane/tab completion correlation protocol'; lat.md/client.md:273 'Delivery and pane/tab completions remain unchanged'. So acknowledged-but-unrepaired, not by design. Not in specs/017, specs/022 or .beads/interactions.jsonl (3 FIFO hits are unrelated). Wire is internally-tagged named-map msgpack (framing.rs:60, protocol.rs:1420-1421, no deny_unknown_fields), so additive optional fields are safe.

**Reviewer: corrections**

(1) On a LOCAL connection only two of the four refusal paths are reachable: 9037 (create_session Err: SessionLimitReached / PTY spawn) and 9058. valid_target is `!context.is_remote || ...` (9013-9015), so 9017 and 9050 ('workspace moved during session creation') are remote-only; 'workspace transfer racing a create' is not a local trigger. (2) 'never reports action_failed' is wrong: agent_api/mod.rs:237-241 returns action_failed('client did not complete the action before timeout') after AGENT_ACTION_COMPLETION_TIMEOUT (1 min). The real defects are the 1-minute delay and that a later unrelated create can complete the stale correlation id with the wrong created_session_id inside that minute. (3) send_error has 22 call sites (grep's 23 includes the definition at 12637), most of them replies on one-shot DispatchAction connections rather than the window stream. (4) SessionInfo already carries launch_id for local clients (protocol.rs:2508-2511) and the client mints a unique launch_id per create, but it is stripped for remote peers (ipc_server.rs:6747-6751), so it cannot serve as the universal correlation token.

**Reviewer: assessment of the proposal**

Direction is right, but it can be smaller and avoid the riskiest parts. A new ServerMessage::CreateSessionFailed variant plus a Hello/Welcome capability is unnecessary: because the enums are named-map encoded, add three optional fields instead - CreateSession.request_id, SessionCreated.request_id, and Error.create_request_id (all #[serde(default, skip_serializing_if)]). The echo is self-describing: a server that echoes an id is claimed by id, a None echo falls back to today's FIFO, an Error with create_request_id removes exactly that entry and fails its ActionCompletion. No capability bit, no new variant, so tools/check-parity-inventory.sh (enumerates ClientMessage/ServerMessage variants at line 500) and the reachability ratchet need no change. Hidden coupling in the proposed 'delete RestoreRuntime.requested': that queue lives on the GPUI thread and is also fed by the reader-owned initial-session bootstrap (main.rs:7128-7133 push_front from shared.initial_session.binding) and skipped for remote targets (8175); moving bindings into the reader-claimed entry needs a shared SessionId-keyed handoff, which is the bulk of the effort and risk. Do it as a second step after id claiming lands. CreateSession literals exist in scribe-cli, scribe-test (4 files) and remote_connection/tests.rs - all compile-enforced edits. Write the three characterization tests first as proposed.

## server-client-dispatch-route-2: Server ClientMessage routing and authorization are default-allow through 16 catch-all arms; one enum mixes three connection roles

- **Lane:** maintainability (2 wildcard arms / 3 invariants in convention (authorization))
- **Reviewer verdict:** Partially confirmed; value 3/5; effort M; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 3/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- crates/scribe-server/src/ipc_server.rs:6744-6838 (dispatch_message router, `other => dispatch_session_control_message`)
- crates/scribe-server/src/ipc_server.rs:6727-6741 (dispatch_session_control_message, `other => debug!(ignored)`)
- `crates/scribe-server/src/ipc_server.rs:6240-6253 (requires_window_control allowlist)`
- crates/scribe-server/src/ipc_server.rs:6279-6308 (share_connection_may_type, `_ =>`)
- crates/scribe-server/src/ipc_server.rs:6996-7029 (session_message_is_authorized, `_ => return true`)
- crates/scribe-server/src/ipc_server.rs:7032-7107, 7112-7167 (sub-dispatchers re-listing every variant, each ending `other => debug!`)
- `crates/scribe-server/src/ipc_server.rs:7125-7127 (CloseWorkspace: no ownership or control check)`
- `crates/scribe-server/src/ipc_server.rs:5262, 5368 (first-frame dispatch catch-alls)`
- crates/scribe-server/src/ipc_server.rs:2664-2672 (out_frame_bytes `_ => OUTPUT_FRAME_NOMINAL_BYTES`)
- `crates/scribe-common/src/protocol.rs:895 (ClientMessage, 66 variants)`

**Evidence**

ClientMessage has 66 variants covering three roles (one-shot first-frame requests, established-session frames, mirror-stream frames). Because one type serves all roles, every dispatch context needs a catch-all for the others: 16 catch-all arms over ClientMessage in ipc_server.rs production code. Each post-Hello variant is named twice - once in the router's `msg @ (A | B | ...)` group and again in the sub-dispatcher - and an unrouted variant falls through two layers to a debug-level 'ignored non-control message' log. Authorization is three separate opt-in lists: requires_window_control (9 variants), share_connection_may_type (wildcard = local-only, fail-closed) and session_message_is_authorized whose `_ => return true` is fail-open; everything else is re-validated per handler (18 session_owned_by_window/attached_contains call sites in ipc_server.rs, 3 owned_session_id). Concrete drift already present: CloseWorkspace { workspace_id } calls workspace_manager.close_workspace with no window-ownership, control or is_remote check, while its siblings MoveSession and ReportWorkspaceTree do check (impact is bounded - close_workspace refuses non-empty workspaces - but it shows the convention is not enforced). Receipts: function-level churn dispatch_message 21 commits, dispatch_workspace_message 13, dispatch_window_message 9 (xray-ipc_server.rs.txt); file 123 commits / 52 fix commits. Client-side ServerMessage coverage has a ratchet (tools/check-reachability.sh, check-parity-inventory.sh); the server side has no equivalent and no test enumerating ClientMessage routing.

**Why it matters**

Adding a ClientMessage variant compiles everywhere with zero edits. The author must remember: router group, sub-dispatcher arm, requires_window_control, share_connection_may_type, session_message_is_authorized (if it carries a session id), remote gating, and out_frame_bytes-style side tables. Forgetting the router = silent debug log; forgetting an authorization list = the message is accepted from a displaced/non-owning connection. Each omission is invisible to the compiler and to CI.

**What the auditor ruled out**

Comments say the sub-dispatchers exist to stay under clippy's cognitive-complexity/too_many_lines budgets (ipc_server.rs:6886-6889) - the split is intentional, the catch-alls are a side effect. share_connection_may_type's wildcard is deliberately fail-closed. Checked git log for past authorization-omission fixes with -S/-G/--grep: none found, so this is a latent-risk and change-cost finding, not a recurring-bug one (confidence 3). Did not audit every handler's ownership check; another auditor owns ipc_server.rs in depth.

**Proposed change**

Keep the wire enum; narrow it once. In a child module crates/scribe-server/src/ipc_server/route.rs add `enum ClientRoute { Session(SessionMsg), Workspace(WorkspaceMsg), Window(WindowMsg), Clipboard(ClipboardAnswer), LanApproval{..}, LocalQuery(LocalQuery), Mirror(MirrorMsg), Control(ControlMsg), FirstFrameOnly(ClientMessage) }` and `fn route(msg: ClientMessage) -> ClientRoute` as ONE exhaustive match with no wildcard. Sub-dispatchers take the narrowed enums, so their 8 'ignored non-X' arms disappear and the variant list exists once. Put the policy on the narrowed types: `SessionMsg::target(&self) -> Option<SessionId>` and `fn needs_window_control(&self) -> bool` implemented by exhaustive match, replacing requires_window_control / the first half of session_message_is_authorized. Add the missing guard to CloseWorkspace (or document why none is needed) as a separate one-line change. Step order: introduce route() and convert dispatch_message first (pure move), then one sub-dispatcher per commit.

**Pinned by**

Existing inline tests in crates/scribe-server/src/ipc_server.rs (tests module from ~line 15700, incl. the 'window not connected' and displaced-controller cases) and crates/scribe-server/src/ipc_server/tests/*.rs; scribe-test workspace_transfer.rs and daemon-driven IPC fixtures. Add one table test asserting every post-Hello ClientMessage variant maps to a non-FirstFrameOnly route.

**Enables / depends on**

Makes per-message authorization a compile-time obligation; gives a natural seam for splitting ipc_server.rs by route (session/workspace/window modules).

**Reviewer: what was re-checked**

Re-read ipc_server.rs:6240-6253 (requires_window_control, 9 variants), 6279-6308 (share_connection_may_type, wildcard is fail-closed to Local), 6727-6741, 6744-6838 (router; final `other =>` falls to the session-control dispatcher whose own `other =>` logs at debug), 6996-7029 (`_ => return true`), 7032-7107, 7112-7167, 7721-7796. The double naming of each variant (router or-group plus sub-dispatcher arm) and the silent two-layer fallthrough are real. CloseWorkspace at 7125-7127 calls workspace_manager.close_workspace with no window-ownership/is_remote check while MoveSession/ReportWorkspaceTree go through checked handlers; workspace_manager.rs:243-259 refuses non-empty workspaces, so impact is bounded as stated. Comments at 5180, 5260, 5268, 6883 confirm the split exists for clippy's cognitive-complexity budget (clippy.toml: 15 / 80 lines). tools/check-parity-inventory.sh only enumerates ClientMessage variants for the client-side inventory; nothing checks server routing. xray confirms churn: dispatch_message 21, dispatch_workspace_message 13, dispatch_window_message 9. No past authorization-omission fix found, so this is change-cost / latent risk, as the auditor conceded.

**Reviewer: corrections**

ClientMessage has 62 variants, not 66 (protocol.rs:895-1378). ipc_server.rs:2664-2672 out_frame_bytes matches on ServerMessage, not ClientMessage, and its wildcard is a deliberate nominal-size default - it does not belong in this finding. I count about 13 catch-alls over ClientMessage in production code (5262, 5368, 6299, 6739, 6836, 6848, 6876, 6892, 7007, 7023, 7107, 7166, 7796), not 16. `_ => return true` in session_message_is_authorized only covers the four variants routed there without a single session id (CreateSession, AttachSessions, ConfigReloaded, FocusChanged), each validated in its own handler; it is fail-open only for a future variant added to that group.

**Reviewer: assessment of the proposal**

The payload-carrying narrowed enums (SessionMsg, WorkspaceMsg, WindowMsg, ...) are the wrong shape: they hand-mirror the fields of ~50 wire variants (CreateSession alone has 8 fields, BeadsIssueWrite 5), creating exactly the duplicated-source-of-truth the rubric penalises, and a single exhaustive route() that destructures and rebuilds every variant cannot fit the 80-line clippy limit, so it would be split into pieces that need wildcards again. A smaller change gets most of the payoff: keep passing ClientMessage, and add one exhaustive, wildcard-free classifier `fn route_of(&ClientMessage) -> Route` (or-pattern groups, fits in <80 lines; clippy counts a match once for cognitive complexity) used by dispatch_message, plus one exhaustive `fn control_policy(&ClientMessage) -> Policy` replacing requires_window_control and the first half of session_message_is_authorized. A new variant then fails to compile in two places; sub-dispatcher catch-alls stay but become unreachable by construction. The CloseWorkspace guard should be a separate, explicitly behavior-changing commit. Risk note: a misclassified variant routes to a sub-dispatcher that silently drops it, and tests do not enumerate routing, so add the table test first.

## connection-caps-3: Per-connection negotiated capabilities live as scattered bools on process-lifetime client state with a partial hand-written reset list

- **Lane:** maintainability (3 bool clusters encoding per-connection state)
- **Reviewer verdict:** Partially confirmed; value 2/5; effort S; regression risk medium
- **Auditor scores:** Interest 2/5, Exposure 4/5, confidence 3/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/main.rs:839-905 (struct Shared: pi_provider, workspace_transfer, workspace_move, tab_transfer AtomicBools, 'False until each connection's Welcome confirms support')`
- `crates/scribe-client/src/main.rs:18648-18690 (ReaderCtx clones of the same four)`
- `crates/scribe-client/src/main.rs:18046-18053 (serve_connection: manual reset of 4 flags + reset_session_controls before Hello)`
- `crates/scribe-client/src/main.rs:21204-21272 (on_welcome: stores 4 atomics, sets clipboard gating, beads_detail/beads_write, beads_flow, session_controls on four other owners)`
- `crates/scribe-server/src/ipc_server.rs:5612-5637 (HelloClaim capability fields) and 2255-2274 (OutputQueueShared capability atomics)`

**Evidence**

Welcome negotiates 9+ capabilities; the client stores them in five different owners (4 AtomicBools on Shared, IpcSink session controls, ClipboardBridge.gating, BeadsPanels enabled/write, BeadsBoards flow). The comment at serve_connection says capabilities 'belong to this connection' and must be reset before Hello so queued work 'cannot reuse a newer server's answer while reconnecting to an older one', but only 5 of the 9 are reset there; set_gating / set_enabled / set_write_enabled / set_flow_enabled have exactly one production call each, in on_welcome, so those four keep the previous connection's value until the next Welcome. Receipts: on_welcome has 20 commits and serve_connection 33 commits in xray-main.rs.txt; 13 commits touched capability bools in protocol.rs since July; each capability name appears on 14-69 production lines across 4-12 files (tab_transfer 46 lines/5 files, pi_provider 60/6, workspace_transfer 68/12).

**Why it matters**

Every new capability needs: Hello field, Welcome field, server HelloClaim field, a client AtomicBool on Shared, a clone into ReaderCtx, a reset line in serve_connection, a store in on_welcome, and reads at use sites. The reset line is the step with no compiler or test pressure, and it is already inconsistent. A stale 'true' lets frames queued during an outage (the outbound queue is drained after Hello) be sent to a server that never agreed to them.

**What the auditor ruled out**

Read the field docs on Shared and the serve_connection comment: the stated invariant is per-connection, so the unreset four contradict the documented rule rather than follow a different one. Server side is fine: its capability atomics live on the per-connection OutputQueueShared and die with the connection. Did not find a past bug caused by a stale capability (git log --grep), so harm is latent; scored accordingly.

**Proposed change**

Introduce `#[derive(Clone, Copy, Default)] struct ConnectionCaps { pi_provider, workspace_transfer, workspace_move, tab_transfer, clipboard_gating, beads_detail, beads_write, beads_flow, session_controls: bool }` in a new child module crates/scribe-client/src/connection_caps.rs with `fn from_welcome(&ServerMessage) -> Option<Self>`. Hold one `Arc<Mutex<ConnectionCaps>>` (or AtomicU16 bitset) on Shared; serve_connection does a single `caps.set(ConnectionCaps::default())` before Hello; on_welcome does a single `caps.set(from_welcome(..))` and then pushes the derived values into ClipboardBridge/BeadsPanels/BeadsBoards from that one struct (also on reset). Delete the four AtomicBool fields from Shared and ReaderCtx. main.rs stays the home of serve_connection/on_welcome/dispatch_server_message, so the perl ratchets keep parsing.

**Pinned by**

Existing serve_connection_* tests in main.rs (~22239-22400) and beads_panel/beads_board capability tests. New test: after a Welcome with all capabilities true, a second serve_connection handshake observes every capability false before its Welcome.

**Enables / depends on**

Shrinks ReaderCtx (42 fields, 7 bool-ish) and removes one recurring edit site from on_welcome/serve_connection.

**Reviewer: what was re-checked**

The scatter is real: main.rs:876-892 four AtomicBools on Shared with the 'False until each connection's Welcome' doc, cloned into ReaderCtx (18672-18682), reset at 18046-18053 together with sink.reset_session_controls(), and stored in on_welcome 21236-21239; clipboard/beads values go to three other owners at 21252-21262. But the headline claim - that the four unreset capabilities contradict the documented rule and should be reset too - does not survive reading the setters. beads_panel.rs:1211-1229 set_enabled(false) is destructive: it clears open panels, pending_requests, pending_writes, in_flight_writes, write_deadlines, notices and more; beads_board.rs:294-302 set_flow_enabled(false) clears all flow state. on_welcome deliberately calls panels.reconnected() (21258) right after the setters, which reads in_flight_writes (beads_panel.rs:1628-1633) to mark unknown outcomes for reconciliation; lat.md/client.md:1390-1397 documents that reconnect contract and the test first_post_reconnect_snapshot_reconciles_in_flight_write_once (beads_panel.rs:4754-4760) pins it. Resetting before Hello would close every open Beads panel and discard in-flight write reconciliation on every reconnect, including routine server handoffs. ClipboardBridge.gating (clipboard.rs:89-105) gates inbound frames only, and nothing arrives before Welcome on a new connection, so a stale value is harmless during the handshake. The four flags that ARE reset are exactly the ones that gate outbound work queued during an outage, which is what the comment at 18046-18048 says. So the reset list is consistent with a narrower rule than the auditor read into it.

**Reviewer: corrections**

The 'only 5 of 9 are reset' inconsistency is not a defect for the beads trio (destructive setters, documented reconnect preservation) or clipboard gating (inbound-only gate). A stale beads capability could matter only when reconnecting to a downgraded server, and the fix there could not be 'push false through set_enabled'. No past bug of this class exists (auditor agrees). Per-capability line/file counts and the '42 fields' figure were not re-derived.

**Reviewer: assessment of the proposal**

As written the proposal regresses behavior: 'pushes the derived values into ClipboardBridge/BeadsPanels/BeadsBoards ... (also on reset)' plus the proposed test ('every capability false before its Welcome') would wipe Beads panel/flow state and break the reconnect-write-reconciliation contract. The defensible remainder is cosmetic: fold the four AtomicBools into one small struct or bitset on Shared with a single reset() and a single store-from-Welcome, leaving clipboard and beads owners alone. That removes four ReaderCtx fields and one four-line edit site, but the edit site is compiler-visible in on_welcome's destructuring anyway, so the payoff is small. If anything is added, a comment at main.rs:18046 stating that only outbound-gating capabilities are reset before Hello, and why the beads/clipboard ones are not, would prevent the next reader from 'fixing' it the way this finding proposes.

## beads-failure-kind-4: Beads write failures are classified by substring of a free-text reason across the IPC boundary

- **Lane:** maintainability (5 error design (stringly error parsed by caller))
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 3/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- crates/scribe-client/src/beads_panel.rs:1562 (`BeadsIssueWriteResult::Failed { reason } if reason.contains("timed out")`)
- `crates/scribe-client/src/beads_panel.rs:459-489 (reason_sentence strips 'bd failed:', 'error:', 'exited with', JSON-looking text)`
- crates/scribe-server/src/beads_board.rs:1025 (`Err(format!("bd {operation} timed out"))`)
- `crates/scribe-server/src/beads_board.rs:1147-1170 (RunError construction, 'bd failed: ..' / 'bd exited with ..' formats)`
- `crates/scribe-server/src/beads_board.rs:723-750 (RunError, WriteError::Failed(String))`
- `crates/scribe-common/src/protocol.rs:569-573 (BeadsIssueWriteResult::Failed { reason: String })`

**Evidence**

This is the only production site in the workspace where behaviour branches on error text (exhaustive grep for contains/starts_with on error-like bindings; all other hits are tests or parsing of the external bd tool's own output). The server's own timeout is produced as the string 'bd {operation} timed out'; the client recognises it by substring to choose a different notice AND to call force_convergence. reason_sentence additionally depends on three server-side format prefixes. beads_board.rs holds 20 of the server's 41 Result<_,String> signatures alongside two half-typed enums (RunError, WriteError) whose Failed(String) arm carries the timeout. Churn: beads_panel.rs 27 commits / 10 fix commits, server beads_board.rs 20 / 6.

**Why it matters**

Rewording the server message, or bd itself emitting stderr containing 'timed out' (e.g. its own database-lock timeout forwarded via 'bd failed: ..'), silently flips the client between the 'didn't respond in time' convergence path and the generic error toast. Neither side's tests cover the other side's string (server test asserts == 'bd issue write timed out', client test fabricates its own reason).

**What the auditor ruled out**

Read lat.md reference tag at beads_board.rs:216 ([[client#Client#Beads Board CLI Data Source#Guarded issue writes]]) and the reason_sentence doc comment: the cleaning exists to tolerate older servers forwarding raw bd envelopes, so some text handling must stay; the timeout branch has no such justification. Server-side classification of bd's stderr at beads_board.rs:1162-1164 is parsing an external tool and is not part of this finding.

**Proposed change**

Add `#[derive(Default)] enum BeadsWriteFailureKind { #[default] Other, TimedOut, ToolUnavailable }` in protocol.rs and an additive `#[serde(default)] kind: BeadsWriteFailureKind` on BeadsIssueWriteResult::Failed. Server: add `WriteError::TimedOut` / `RunError::TimedOut` produced at beads_board.rs:1025 and 1147 instead of a formatted string, mapped to kind=TimedOut with the same reason text. Client: match `Failed { kind: TimedOut, .. }`; keep the substring guard only as `kind == Other && reason.contains(..)` for servers that predate the field, with a comment naming the sunset. Old clients ignore the extra map key.

**Pinned by**

Server: beads_board.rs tests at ~2516 and ~2576 (timeout result). Client: beads_panel.rs test at ~4727 (TIMEOUT_TITLE notice). Add a protocol.rs decode test for a Failed frame without `kind`.

**Reviewer: what was re-checked**

beads_panel.rs:1562 branches on `reason.contains("timed out")` to choose the warning notice AND call force_convergence; the generic Failed arm at 1571-1582 does neither. The server produces that text at beads_board.rs:1025 (`bd {operation} timed out`), carried as a bare String through WriteError::Failed (746-750, 312, 328-329, 918-924) into BeadsIssueWriteResult::Failed{reason} (protocol.rs:569-573). beads_board.rs:920 also forwards bd's own stderr as `bd failed: {detail}`, so bd output containing 'timed out' takes the same client branch. reason_sentence (beads_panel.rs:459-489) depends on the 'bd failed:' and 'exited with' prefixes built at beads_board.rs:1170-1173. Tests on each side pin only their own string (server beads_board.rs:2516, 2576). lat.md/client.md:1386-1388 documents that a timeout Failed is treated differently 'because its outcome is unknown', so the distinction is intended behavior carried by an untyped channel. Grep for contains("timed out") across the client confirms this is the only production site. Not tracked in specs/017, 022 or beads.

**Reviewer: corrections**

beads_board.rs:1147 ('bd board query timed out') is the board-refresh path returning RunError, not the issue-write path; it never reaches BeadsIssueWriteResult, so adding RunError::TimedOut there is outside this finding. Practical harm is small: misclassifying a bd-internal timeout as 'outcome unknown, re-read' is arguably the safer branch. This is a fragility/cross-crate-contract finding with low severity.

**Reviewer: assessment of the proposal**

Works, with two trims. Drop the speculative ToolUnavailable variant (nothing consumes it). Prefer a plain `#[serde(default)] timed_out: bool` on Failed over a new enum: an enum field makes an older client fail to decode the whole frame if a newer server ever sends a variant it does not know, unless #[serde(other)] is added; a bool has no such hazard. Server: add WriteError::TimedOut produced where 1025's error is mapped (the run helper returns String today, so either return a small enum from it or set the flag at the one call path that maps the write timeout), keep the reason text unchanged so old clients still match by substring. Client: match `Failed { timed_out: true, .. }` first and keep the substring guard as the fallback for pre-field servers. All Failed constructors (beads_board.rs:229, 250, 280, 295, 329; ipc_server.rs:7505; scribe-test daemon.rs/cmd_socket.rs; tests) are compile-enforced edits. With the fallback retained this is behavior-preserving and covered by the existing server/client tests plus one decode test for a frame without the field.

## launch-id-newtype-5: launch_id / env_envelope_id is an unvalidated wire String that is joined into filesystem paths and keystore account names

- **Lane:** stability (5 String-typed ids)
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Severity 2/5, Likelihood 1/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-common/src/ids.rs:58-72 (new_launch_id; comment explaining why it stays a bare String)`
- `crates/scribe-common/src/protocol.rs:948-952 (CreateSession.env_envelope_id: Option<String>)`
- `crates/scribe-server/src/env_store/store.rs:80-82 (envelope_path: join(format!("{launch_id}.envz")))`
- `crates/scribe-server/src/env_store/store.rs:135, 175, 189, 210-216 (write/move/delete paths built from the same string)`
- `crates/scribe-server/src/env_store/keystore.rs:43-45 (account_for)`
- `crates/scribe-server/src/session_manager.rs:2262-2268 (prepare_restore_env_file passes the wire id straight to read_envelope)`
- `crates/scribe-server/src/ipc_server.rs:6747-6751 (remote connections have the id cleared)`

**Evidence**

The same identity travels under two names (launch_id 27 String fields, env_envelope_id 13) from the client's persisted restore snapshot and CreateSession into the server, where four call sites format it into `<state>/restore/env/<window>/<launch_id>.envz` for read, atomic write, cross-window move and delete, with no charset or separator check anywhere on the path (SessionLaunchRequest::normalize does not touch it). An id containing '../' resolves outside the per-window directory; delete_envelope would remove an arbitrary '*.envz'-suffixed path and write_envelope would create one. SessionId/WorkspaceId/WindowId, by contrast, are Uuid newtypes whose Display cannot contain separators.

**Why it matters**

Today the only senders are same-uid local clients (SO_PEERCRED check at ipc_server.rs:4735; remote peers have the field cleared), so this is not a privilege boundary - but the guarantee rests on one `*env_envelope_id = None` line in dispatch_message and on every future create path (agent API, CLI, share join) remembering it. A corrupted or hand-edited restore snapshot is enough to make the server touch files outside its env directory.

**What the auditor ruled out**

Read the ids.rs comment: the newtype was rejected 'because the wire, the on-disk snapshot, and the envelope filename all carry them as text' - a `#[serde(transparent)]` newtype over String carries the same text, so the stated reason does not rule it out. Tests use non-UUID ids such as "launch-42" (ipc_server.rs:16028), so validation must be a charset rule, not Uuid parsing. specs/017 items 30/31 cover envelope-id bootstrap, not validation. Severity kept low because exploitation needs same-uid access.

**Proposed change**

Add `#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)] #[serde(try_from = "String", into = "String")] pub struct LaunchId(String)` to scribe-common/src/ids.rs, accepting only 1..=64 chars of [A-Za-z0-9_-]; `new_launch_id() -> LaunchId`. Step 1 (smallest, no type churn): validate at the single sink - make env_store::store::envelope_path return StoreError::InvalidLaunchId for anything outside that charset (covers all four path builders and the keystore account). Step 2: change CreateSession.env_envelope_id, LaunchRecord.launch_id, ManagedSession/LiveSession/HandoffSession fields to Option<LaunchId>; a bad id then fails at decode with a clear error instead of at file I/O.

**Pinned by**

env_store/store.rs unit tests (round-trip, move, delete); handoff_tests.rs fixtures; protocol.rs CreateSession compat tests at ~4659. New test: envelope_path rejects '../x' and 'a/b'.

**Enables / depends on**

Collapses the launch_id / env_envelope_id naming split into one type.

**Reviewer: what was re-checked**

ids.rs:60-72 mints UUID strings and documents the deliberate choice to keep launch ids as bare Strings. The server never validates the wire value: protocol.rs:951-952 Option<String>; session_manager.rs:351-359 normalize() does not touch it; env_store/store.rs:80-82 joins `format!("{launch_id}.envz")` onto the per-window dir, and 135 and 189 do the same directly; keystore.rs:43-45 interpolates it into the account name. PathBuf::join means an id with '../' escapes the directory and an absolute id replaces the base entirely, affecting read (112), atomic write (135), transfer copy (175/189) and delete (211). Mitigations are as the auditor described: remote peers have the field cleared at ipc_server.rs:6747-6751 and are refused by share_connection_may_type 6294-6297, and local senders are same-uid, so this is defense-in-depth with no privilege boundary crossed today. Production minters (restore_replay.rs:127-159, scribe-cli main.rs:691) always produce UUIDs; every literal test id in the workspace matches [A-Za-z0-9_-]{1,64} (checked by grep). specs/017 item 30 concerns ids being None, not validation; nothing in specs/006 or beads addresses traversal.

**Reviewer: corrections**

envelope_path is NOT the single sink: write_envelope (store.rs:135) and the transfer target (store.rs:189) build their paths with dir.join(format!(..)) without calling envelope_path, so 'validate in envelope_path covers all four path builders and the keystore account' is false - Step 1 as written would leave the write and copy sinks open. gc.rs:288 is a test helper. The '27 / 13 String fields' counts were not re-derived. Exposure is rightly rated 1.

**Reviewer: assessment of the proposal**

Step 1, corrected: add one `fn checked_launch_id(&str) -> Result<&str, StoreError>` (new StoreError::InvalidLaunchId) and call it at the top of read_envelope, write_envelope, stage_envelope_transfer and delete_envelope, or make 135/189 go through a shared file-name helper; that also protects keystore::account_for because the store calls it after the check. This is small and low-risk. Step 2 (serde try_from newtype on CreateSession, LaunchRecord, handoff structs) is not worth it and carries a worse failure mode: one malformed id would fail decoding of the entire CreateSession frame or the entire persisted restore snapshot / handoff payload instead of degrading one envelope lookup, and it churns ~40 String fields across client, server, handoff and tests for a same-uid-only hazard. If a type is wanted, keep it server-internal (constructed at the env_store boundary), not in serde. Not strictly behavior-preserving (rejects ids that were previously accepted), though no production or test id is affected.

## settings-unknown-key-ok-6: apply_config_key returns Ok for an unrouted settings key, so the settings window reports 'Saved' for an edit that changed nothing

- **Lane:** stability (4 swallowed failure / 2 wildcard arm)
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Severity 2/5, Likelihood 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- crates/scribe-client/src/settings/apply.rs:31-77 (apply_config_key; line 74 `_ => tracing::debug!(key, "unhandled settings key")` then Ok(()))
- `crates/scribe-client/src/settings/apply.rs:11-28 (apply_settings_change: still calls save_config after the no-op)`
- `crates/scribe-client/src/settings/window.rs:1368-1397 (commit: Ok => status 'Saved ..')`
- `crates/scribe-client/src/settings/window.rs:3182-3185 (action dispatch: unknown key is made loud on purpose)`

**Evidence**

Settings edits cross from window.rs to apply.rs as a dotted string key plus serde_json::Value, serialized to a JSON string and re-parsed in the same process; apply.rs matches 148 string-literal key arms. Every second-level applier rejects an unknown key with Err (20 `_ => return Err(format!("unhandled .. key"))` arms), but the top-level prefix router logs at debug and returns Ok, after which the config is rewritten unchanged and commit() shows the success line. The sibling action dispatcher in window.rs handles the same situation with 'Settings bug: no handler is wired to {key}' and a comment saying it is 'kept loud rather than silent'. Churn: apply.rs 18 commits, window.rs 47 commits / 15 fix commits; apply.rs co-changes with model.rs and values.rs (6 each).

**Why it matters**

Adding a new top-level config group (the last ones were github_ci, remote, notifications, agent_api) and wiring the control in the model without adding the prefix arm yields a control that says 'Saved' and reverts on reload; nothing fails in tests or CI. commit()'s own comment records that success and rejection once 'look[ed] identical' and were deliberately separated - this arm reintroduces that for unknown keys.

**What the auditor ruled out**

Checked every literal key in settings/window.rs, model.rs and values.rs against the prefix list: all current non-action keys are routed, and 'action.*' keys never reach apply.rs, so making the arm an error changes no current behaviour. The file header says it was ported from the webview-era message protocol, which explains the lenient default (a webview could send keys the Rust side did not know).

**Proposed change**

Change apply.rs:74 to `_ => return Err(format!("unhandled settings key: {key}"))`. Optionally follow up by replacing the JSON-string hop (commit builds a JSON object, to_string, apply_settings_change parses it) with a direct call to apply_config_key on the loaded config - same module boundary, no re-parse.

**Pinned by**

Existing apply.rs unit tests and window.rs tests at ~9674 that call apply_config_key. New test: apply_config_key(&mut cfg, "nonexistent.key", &json!(true)) is Err.

**Reviewer: what was re-checked**

settings/apply.rs:31-77: the top-level router's final arm is `_ => tracing::debug!(key, "unhandled settings key")` followed by Ok(()); apply_settings_change (11-28) then saves the unchanged config, and window.rs:1379-1382 reports the success status. Every second-level applier rejects unknown keys with Err (apply.rs:114, 164, 192, 231, 270, 311, 349, 430, 464, 487, 531, 588, 627, 666, 730, 1000), and window.rs:3182-3185 makes the analogous unknown action key loud on purpose with a comment saying so. The header (apply.rs:1-4) shows the lenient default is a webview-era leftover, not a decision. Strong extra evidence the auditor did not cite: settings/mod.rs:40-55 `every_page_control_routes_through_apply` walks every control on every page and panics if apply_config_key returns Err - today that parity test passes vacuously for any control whose top-level prefix is unrouted, so the Ok arm defeats an existing ratchet. I grepped the settings module's dotted keys: prefixes in use are appearance, theme, agent_api, terminal, ai_states, keybindings, workspaces, github_ci (only github_ci.enabled), update, notifications, remote, plus action.* which never reaches apply; all are routed, so the change alters no current behavior. Note github_ci is matched as the exact key, so a second github_ci.* control would hit the silent arm.

**Reviewer: corrections**

There are about 17 'unhandled ... key' Err arms in the second-level appliers (14 of the `return Err(format!("unhandled` form plus 3 tail-expression ones), not 20; the '148 key arms' figure is roughly right (I count ~157 literal-key arm lines). The claim that 'nothing fails in tests' is slightly overstated: the parity test already asserts each control has a readable value, it just cannot detect a missing apply prefix.

**Reviewer: assessment of the proposal**

The one-line change (`_ => return Err(format!("unhandled settings key: {key}"))`) is correct and is fully validated by the existing parity test, which then becomes a real exhaustiveness check over the model; if any current key were actually unrouted, that test would fail immediately rather than at runtime. commit() already renders Err as '<label> was not saved - ...'. No ratchet script reads apply.rs. Skip the optional follow-up (removing the JSON-string hop in commit/apply_settings_change): it is stable code with no failure attached and would only add churn.

## Examined and found sound

- Result<_, String> in client server_lifecycle.rs (24), common macos_launchd.rs (19), server updater/macos_install.rs (18): terminal failure reasons for log/update UI; control-relevant outcomes are already typed (SwapOutcome, LaunchdSlotGuard, connect error struct with cold_restart_required). No caller parses them.
- Result<(), String> on the client reader loop (main.rs run_reader/dispatch_server_message/serve_connection, 19): means 'connection ended, here is why'; every Err is logged and redialed uniformly (remote path wraps it in Failure::Transport). Three Err strings act as control signals ('remote window is available to rejoin') but no caller distinguishes them, so a typed enum would add nothing today.
- settings/server_action.rs (19): one-shot settings request/reply helpers whose strings go straight to the settings status line (UI boundary). Minor wart only: a ServerMessage::Error reply is shown as a Debug dump via 'unexpected server response: {other:?}'.
- Client ServerMessage dispatch catch-alls (13 `other => unhandled_server_message` arms in main.rs): deliberate - they warn and count, server_message_variant names every variant, and tools/check-reachability.sh + check-parity-inventory.sh fail when a variant is unnamed or unhandled without an inventory row.
- LayoutAction: TerminalView::handle_layout_action is exhaustive (unhandled variants are listed explicitly and ratcheted); mirror_window.rs:572 `_ => return` is a legitimate three-variant subset.
- share_connection_may_type wildcard (ipc_server.rs:6305): fail-closed (local identity only) for any unlisted message.
- Pi/background-wait downgrade filters (protocol.rs:2579-2613 and ipc_server.rs:2437-2459) use wildcards and duplicate the variant list in two crates, but I enumerated ServerMessage fields carrying AiProvider/AiProcessState/SessionInfo and both lists are complete; 1 commit of churn.
- Unrendered window status string (set_status, 28 writers, never read): looks like a swallowed-error sink, but lat.md/client.md:4591 documents it as intentional ('internal plumbing noise is kept off the user surface'). Residual nits only: the Shared.status doc comment (main.rs:849-851) and lat.md/client.md:1083/1151 still say it is shown in the status bar.
- Id newtypes: SessionId/WorkspaceId/WindowId via define_id!, PaneId(u32), PromptId(u64); only 5 raw as_uuid escapes in production (sorting and X11 id packing). No cross-kind id conversions found. issue_id (58) and head_sha (45) Strings are external identifiers; request_id u64 (79) spans separate message families that never share a table.
- `let _ =` (11 production sites), `.ok();` statements (45) and drop(result) (~67): read the server and client main-path ones; all are best-effort cleanup (remove_file of flags/temps), closed-channel sends, or values that are not Results. restore_state.rs:429 drop(save_index) is safe because the snapshot file is deliberately left on disk.
- State machines are generally real enums (OutboundAdmission, SessionInputState, TearRequest, RestorePlacement, WindowLifecycle, PendingCreate). Only 3 'only valid/meaningful when' comments exist in production code. Large Option clusters on HandoffSession/SessionInfo/KittyCommandControls are wire-evolution or protocol-parameter structs, not hidden state machines.

## Not covered

Mutex-poison handling: the client has ~316 skip-on-poison lock sites (`if let Ok(g) = x.lock()` / `let Ok(..) else return` / `.lock().ok()`) against 12 recover-with-into_inner sites; I counted but did not audit them for half-applied state (panic strategy is unwind, so they are reachable only after a panic) - this belongs to the concurrency lens. I did not audit every server handler's ownership check individually (finding 2 rests on the dispatch structure plus one concrete unguarded handler). TerminalView (32 Option fields), SettingsWindow (18), LiveSession (15) and ManagedSession (17) Option clusters were ranked by script but not read field-by-field. scribe-remote-core (28 wildcard arms) and scribe-pty (17) wildcards were not classified beyond confirming none match on ClientMessage/ServerMessage. The Flutter/Dart side and scribe-test were out of scope. Nothing was executed: all failure paths are derived from reading code, tests and docs.
