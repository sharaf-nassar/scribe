# Audit findings: client-ipc-runtime

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Per window: `prepare_window_backend` (main.rs:16523) builds one `Shared` (main.rs:839, 43 fields: 30 `Arc<Mutex<_>>`, 8 atomics, `RedrawSignal`), an `IpcSink`, and an `IpcThread`. `start_ipc_thread` spawns an unjoined OS thread with a current-thread tokio runtime running `supervise_connection`: spawn drain/pacer/expiry once, then loop dial -> `serve_connection` (Hello, then select! of `run_reader` / `run_writer` / `LinkWatch::monitor`) -> backoff. Remote windows use `remote_connection::supervise` instead.

State sharing is almost entirely shared-memory: the reader thread folds each `ServerMessage` into a `Shared` mutex and calls `generation.bump()`; the GPUI thread re-reads on wake. Only ordered pane bytes use channels (ipc_bridge.rs bounded inbound queue with coalesce/drop/resync; bounded outbound queue with refuse/tear). GPUI-only work is "parked" in Vec/Option slots (bells, ai_notices, workspaces, server_topology, clipboard, agent_prompt) and drained by a 200 ms lifecycle tick.

`ReaderCtx` (main.rs:18648) is a field-by-field clone of 37 `Shared` fields. `dispatch_server_message` (main.rs:19965) names 72 of 79 variants and routes 13 families to `on_*_message` handlers that re-match the whole enum.

Adding one ServerMessage variant with new state touches about 12 places: protocol enum, `server_message_variant`, dispatch arm, family handler, two reachability-baseline counts, `Shared` decl + init, `ReaderCtx` decl + clone, an `update_*` wrapper, exit/reconnect cleanup, render read, scribe-test's exhaustive match. Only three are compiler-forced.

Connection outcome is `Result<(), String>`; the supervisor re-derives the cause from shared flags.

## client-ipc-create-correlation-1: CreateSession replies are matched by queue position in two separate FIFOs; one server Error or lost ack shifts every later pane/tab/launch-binding for the window's life

- **Lane:** stability (invariants-in-conventions / wire evolution)
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Severity 3/5, Likelihood 2/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/ipc_bridge.rs:1291 (PendingCreates)`
- `crates/scribe-client/src/ipc_bridge.rs:1534 (IpcSink::enqueue_create_session)`
- `crates/scribe-client/src/ipc_bridge.rs:1573 (IpcSink::claim_pending_create)`
- `crates/scribe-client/src/ipc_bridge.rs:1587 (IpcSink::invalidate_pending_create_origin)`
- `crates/scribe-client/src/main.rs:21522 (open_created_tab)`
- `crates/scribe-client/src/main.rs:20639 (on_server_error)`
- `crates/scribe-client/src/main.rs:18127 (serve_connection teardown)`
- `crates/scribe-client/src/main.rs:7061 (TerminalView::sync_launch_binding pops restore.requested)`
- `crates/scribe-client/src/main.rs:8163 (TerminalView::request_pane_session pushes restore.requested)`
- `crates/scribe-server/src/ipc_server.rs:9009 (handle_create_session: 4 send_error exits)`
- `crates/scribe-common/src/protocol.rs:1519 (ServerMessage::SessionCreated)`

**Evidence**

`SessionCreated` carries no echo of the request, so the reader pops the head of `pending_creates.requests` to decide Tab vs Pane and which `ActionCompletion` to report (open_created_tab), while the GPUI thread independently pops `restore.requested` to bind a launch record to the first live session without one. The server answers a failed create with a bare `Error { message }` on four paths (wrong remote window, `create_session` failure incl. the 256-session limit and PTY spawn failure, workspace moved, session vanished). `on_server_error` only sets `origin_uncertain`; neither FIFO is popped. On a local reconnect `serve_connection` likewise only invalidates origin; only the remote path (`reset_remote_outbox`) clears the FIFO. Same bug class already fixed three times: 7e2335be, f58fe9b2 (split became a tab), eb74e7df. docs/solutions/runtime-errors/rejected-ai-create-contaminates-shell-origin.md states the fix 'does not claim to repair the existing pane/tab completion correlation protocol', and lat.md/client.md:273 says 'Neither reconnect nor draining the FIFO proves alignment again. Delivery and pane/tab completions remain unchanged'. lat.md/client.md:713 records the same positional rule for CreateWorkspace -> WorkspaceInfo.

**Why it matters**

Trigger: a new-tab create is refused (e.g. PTY spawn failure) leaving a stale `Tab(..)` at the head. The user then splits a pane: its `SessionCreated` claims the stale `Tab` entry, so the split's session is inserted as a strip tab, the split's pending pane stays on its skeleton, a stale agent `ActionCompletion` is reported Completed with the wrong session id, and the failed launch's binding is attached to the wrong session (so a cold restart relaunches the wrong command there). The real `Pane` entry is now the head, so every later create is off by one until the client process restarts. A create written just before a hot-upgrade tear whose ack is lost produces the same shift.

**What the auditor ruled out**

Read both solution docs and lat.md/client.md:273 and :713; they confirm the residual rather than refute it. Checked that `existing` only guards attach echoes, that nothing pops on Error, and that the local reconnect path never resets the FIFO. grep of specs/017 found no disposition. Not found in .beads (only interactions.jsonl is present). I did not run the scenario.

**Proposed change**

1) Add `#[serde(default, skip_serializing_if = "Option::is_none")] launch_id: Option<String>` to `ServerMessage::SessionCreated`, filled from the `env_envelope_id` the request already carries (same additive pattern as `ai_launch_origin`, pinned by the existing additive-decode test style). 2) Replace `PendingCreates.requests: VecDeque` with `HashMap<String /*launch_id*/, (PendingCreate, bool)>` plus the old FIFO as fallback when the server sends `None`. 3) Make `restore.requested` a map keyed by `LaunchBinding.launch_id` the same way. 4) Optionally add `launch_id` to the create-failure `Error` so the entry is removed and its completion reported Failed. With keyed lookup an unanswered create is an inert leftover instead of a shift.

**Pinned by**

Existing: main.rs `serve_connection_lost_create_ack_reconnect_keeps_only_proven_origin` (main.rs:22343); ipc_bridge tests `create_session_answers_are_claimed_once_each`, `pending_create_origin_tracks_replay_values_and_rolls_back`, `refused_create_leaves_nothing_to_claim`. Needed: a dispatch-level test 'Error after a tab create, then a pane create: the SessionCreated is filed as a pane and completes the pane's action', and an old-server (`launch_id: None`) fallback test.

**Enables / depends on**

Lets `origin_uncertain` and its invalidation calls be deleted once servers echo the id; same pattern applies to CreateWorkspace -> WorkspaceInfo.

**Reviewer: what was re-checked**

Re-read every cited site. ipc_bridge.rs:1291-1295 PendingCreates is a VecDeque plus origin_uncertain; enqueue_create_session (1534-1558) pushes before enqueue and pops back only on local refusal; claim_pending_create (1573-1579) pops the head unconditionally; invalidate_pending_create_origin (1587-1589) only sets the flag. main.rs:20639-20642 on_server_error pops nothing; main.rs:18127-18130 (serve_connection tail) only invalidates origin and discards input. open_created_tab (main.rs:21522-21572) decides Tab vs Pane and which ActionCompletion to report purely from the popped head. Server: ipc_server.rs:9017, 9037, 9050, 9058 are four bare send_error exits with no SessionCreated; MAX_SESSIONS=256 at session_manager.rs:39. Second FIFO: main.rs:7071 pops restore.requested for the first live session without a binding; 8175-8176 pushes it. protocol.rs:1519-1527 SessionCreated has no request echo. The residual is explicitly acknowledged, not designed-in: docs/solutions/runtime-errors/rejected-ai-create-contaminates-shell-origin.md ('does not claim to repair the existing pane/tab completion correlation protocol') and lat.md/client.md:273 ('Delivery and pane/tab completions remain unchanged'). Nothing in specs/017, specs/022 or .beads/interactions.jsonl dispositions it. Commits 7e2335be, f58fe9b2, eb74e7df exist with the stated subjects. I did not execute the scenario; the trigger path follows from the code.

**Reviewer: corrections**

(1) The local reconnect keeping the FIFO is deliberate, not an oversight: main.rs:18104-18110 says a CreateSession queued but unwritten before the stream died is still sent after the redial, so the FIFO cannot simply be cleared there; that is exactly why a keyed lookup is the right fix. (2) restore.requested is only pushed for non-remote windows (main.rs:8175), so the launch-binding half does not apply to remote windows. (3) Framing is msgpack named maps (framing.rs:60 to_vec_named), so the additive Option field is wire-safe, as with ai_launch_origin. (4) .beads contains only interactions.jsonl; 'not tracked' means not found there.

**Reviewer: assessment of the proposal**

Sound and the right shape. The client already sends env_envelope_id: Some(launch_id) on every create (ipc_bridge.rs:1552) and the server already retains a per-session launch_id that the client reads back from chrome metadata (main.rs:7112), so echoing it is cheap. Points to get right: (a) the server also emits SessionCreated as the AttachSessions ack; send launch_id only on the genuine create answer (or keep the `existing` guard) so the id also disambiguates echo vs create. (b) Step 4 (launch_id on the create-failure Error, or a dedicated CreateFailed) should not be optional: without it a keyed entry is inert but its ActionCompletion is never reported Failed and origin_uncertain cannot be retired. (c) Old-server fallback needs a rule for 'None': prefer a Welcome capability bit over inferring from the first answer. (d) SessionCreated is constructed/matched in ~9 files (server ipc_server.rs, attach_flow.rs, scribe-test fixtures, scribe-cli), all need the new field. (e) restore.requested can be keyed by LaunchBinding.launch_id with no wire change once the id arrives on SessionCreated. tools/check-reachability.sh is unaffected (no new variant unless CreateFailed is added, which then needs a dispatch arm and the variant table entry).

## client-ipc-drain-death-2: One panic in the pane-batch worker permanently closes the window's inbound drain; every pane freezes with only log lines, and reconnect cannot revive it

- **Lane:** stability (concurrency & lifecycle (detached tasks, unsupervised thread))
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk medium
- **Auditor scores:** Severity 4/5, Likelihood 2/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/ipc_bridge.rs:716 (run_drain: JoinError -> return)`
- `crates/scribe-client/src/ipc_bridge.rs:651 (impl Drop for InboundReceiver: DrainState::Closed)`
- `crates/scribe-client/src/main.rs:18316 (spawn_drain: three detached tokio::spawn)`
- `crates/scribe-client/src/main.rs:17743 (supervise_connection: in_rx.take() + spawn_drain once per window)`
- `crates/scribe-client/src/main.rs:21715 (forward_inbound: warn and drop on InboundClosed)`
- `crates/scribe-client/src/main.rs:18392 (run_frame_pacer returns on JoinError)`
- `crates/scribe-client/src/main.rs:18592 (run_sync_expiry returns on JoinError)`
- `crates/scribe-client/src/main.rs:17702 (start_ipc_thread: unjoined std::thread::spawn)`
- `crates/scribe-client/src/terminal.rs:1448 (PaneGrid::with_stream returns None on poison)`
- `crates/scribe-client/src/session_lifecycle.rs:110 (decode_replay_off_thread: the per-session recovery this path lacks)`

**Evidence**

Since 872925f5 (2026-12-21) `run_drain` applies each batch in `spawn_blocking`. If that closure panics, the JoinError arm logs 'terminal batch worker stopped; closing the inbound drain' and returns; the `apply` closure is gone and dropping the receiver marks the queue Closed. The drain is spawned exactly once per window (`in_rx.take()`), outside the reconnect loop, so no redial recreates it. From then on `forward_inbound` logs 'inbound drain closed; dropping pane event' for every PtyOutput frame of every pane. The local connection stays up and keystrokes still reach the PTYs. The pacer and sync-expiry tasks have the same return-forever arm. The IPC thread itself has no JoinHandle, panic guard or liveness signal: if it panics, `connected` stays true and GPUI-side `if let Ok(..) = shared.x.lock()` sites skip silently. By contrast the replay-decode worker turns the same JoinError into a per-session error plus `RequestSnapshot`.

**Why it matters**

The batch worker parses untrusted PTY bytes (VT parser, grid, image scene apply). A single panic there (one pane, one escape sequence) converts into: all panes of the window stop updating, the user types blind, the connection dot stays green, nothing is rendered (see the status finding), the log floods at PTY frame rate, and only restarting the client process recovers. For a remote window `send_remote`/`wait_applied` return Err, so the reader fails, redials, and fails again until MAX_RETRIES.

**What the auditor ruled out**

Looked for a respawn or supervisor: `spawn_drain` has one call site; no catch_unwind or panic hook in crates/scribe-client/src/*.rs; release profile does not set panic=abort, so tokio does capture the panic. No recorded incident in docs/solutions or `git log --grep panic` for this path, so likelihood is inferred, not observed. The workspace denies unwrap/indexing in its own code, which lowers but does not remove the risk (dependencies parse the bytes).

**Proposed change**

Smallest: make drain lifetime a connection concern. `spawn_drain` returns its JoinHandle; `supervise_connection` creates a fresh `inbound_channel()` and drain per loop iteration (store `in_tx` on `IpcThread` as today, replace it on respawn) and `serve_connection`'s select! gains a `drain_handle` arm that ends the connection with a typed 'drain stopped' error. On that error the supervisor calls `PaneGrids::forget` for attached sessions so the redial's `AttachSessions` replay rebuilds clean grids (also clears the poisoned `PaneGrid.stream`). Pacer/expiry: log and continue the loop instead of returning. Add a drop guard in `start_ipc_thread` that on unwind stores `connected=false` and marks `WindowLifecycle` as backend-lost so the window can say so.

**Pinned by**

Existing drain tests in ipc_bridge.rs (`drain_coalesces_firehose_into_few_per_pane_batches`, `inbound_overflow_requests_a_snapshot_for_the_dropped_pane`). Needed: a test whose `apply` closure panics once and asserts a later event is still applied after the supervisor respawns the drain.

**Enables / depends on**

Pairs with the typed ConnectionEnd finding (a DrainStopped variant).

**Reviewer: what was re-checked**

ipc_bridge.rs:716-745: run_drain moves `apply` into spawn_blocking and on JoinError logs 'terminal batch worker stopped; closing the inbound drain' and returns; Drop for InboundReceiver (651-659) sets DrainState::Closed, after which InboundSender::open (489-495) fails every send. main.rs:17743-17752: in_rx.take() and spawn_drain run once, before the reconnect loop; spawn_drain (18316-18343) detaches three tokio::spawn tasks; grep shows a single call site. forward_inbound (21715-21721) only warns per event. run_frame_pacer (18405-18412) and run_sync_expiry (18606-18612) return on JoinError. start_ipc_thread (17702-17717) is an unjoined std::thread::spawn with no guard. terminal.rs:1448-1455 with_stream returns None forever on a poisoned stream mutex. No catch_unwind/panic hook in the client; Cargo.toml has no panic=abort, so tokio captures the panic. session_lifecycle.rs:110-122 shows the contrasting per-session recovery. No incident found in docs/solutions; likelihood is inferred (workspace denies unwrap/indexing; residual risk is the alacritty/vte forks and image decode).

**Reviewer: corrections**

(1) The failure mode predates 872925f5: before it, `apply` ran inline in the same detached task (diff line '-        apply(coalesce(batch));'), so a panic killed that task and dropped the receiver the same way; 872925f5 only made the path explicit and logged. (2) Severity is overstated at 4: sessions live on the server and a client restart reattaches them; this is a frozen window with a misleading green dot, i.e. 3. (3) The remote 'fails and redials until MAX_RETRIES' claim holds only through wait_applied at main.rs:19900 during a restore; forward_inbound swallows send_remote errors. (4) Additional hazard the auditor missed: resolve_batch_panes (main.rs:18429) does `let Ok(live) = attached.lock() else { return empty }`, and apply_batch holds the `attached` guard across apply_pane_op for PromptMark ops (18366-18371); a panic there poisons `attached`, so even a revived drain would drop every batch unless that lock is recovered.

**Reviewer: assessment of the proposal**

The goal is right but per-connection channel+drain recreation is heavier than needed and changes behaviour on every ordinary reconnect (queued events dropped, in_tx replaced under a reader that may still hold a clone, interplay with remote wait_applied/reset_remote_outbox). Smaller alternative with most of the payoff: keep one drain, make `apply` re-creatable (every capture is an Arc, so require F: Clone or pass a factory), and on JoinError do what decode_replay_off_thread does: log, forget/replace the pane grids of the sessions in the failed batch (their stream mutex is poisoned), recover the `attached` lock with into_inner, request_snapshot for those sessions through the sink the drain already holds, set DrainState::Idle and continue. Pacer and expiry: log and continue is fine because a poisoned stream makes with_stream a no-op, so there is no panic loop. The IPC-thread drop guard (connected=false plus a lifecycle 'backend lost' mark) is a separate small change and worth doing. A unit test with an apply closure that panics once is feasible with the existing ipc_bridge test harness.

## client-ipc-connection-scoped-state-3: Connection-scoped server mirrors live in the window-lifetime `Shared` and are reset by hand in six places; `agent_activity` is never reset and sticks after a reconnect

- **Lane:** maintainability (invariants-in-conventions / lifecycle)
- **Reviewer verdict:** Partially confirmed; value 3/5; effort M; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/main.rs:839 (struct Shared)`
- `crates/scribe-client/src/main.rs:18045 (serve_connection: capability + session-control resets before Hello)`
- `crates/scribe-client/src/main.rs:18127 (serve_connection: teardown resets)`
- `crates/scribe-client/src/main.rs:17831 (connection_ended: transfers/moves disconnected)`
- `crates/scribe-client/src/main.rs:21204 (on_welcome: ci replay, clipboard gating, beads panels/boards, share self id)`
- `crates/scribe-client/src/remote_connection.rs:85 (Recovery::retire: clipboard + agent_prompt, remote only)`
- `crates/scribe-client/src/remote_connection.rs:155 (attempt: RemoteChrome::new, reset_remote_outbox)`
- `crates/scribe-client/src/main.rs:18802 (on_agent_activity)`
- `crates/scribe-server/src/ipc_server.rs:15539 (spawn_agent_activity_forwarder: edge-only, no replay)`
- `crates/scribe-server/src/agent_api/activity.rs:109 (rebroadcast_active: only called for workspace moves)`

**Evidence**

Nothing in the type system says which `Shared` fields describe the current connection. Resets are spread over serve_connection (start and end), connection_ended, on_welcome, the first SessionList arm, `Recovery::retire` and `attempt`. Fields that mirror server state but have no reset on a local reconnect: `agent_activity`, `agent_prompt` and `clipboard` pending work (cleared only for remote windows in `retire`), `lan` parked approvals, `mirror_feeds`, `find`. Verified defect: `AgentActivity` is an edge stream the server never replays (not in Welcome or SessionInfo; `rebroadcast_active` has two call sites, both workspace moves), and the client set is only edited by edges or session exit, so a clear edge emitted while this window is disconnected (outbound tear, hot upgrade, server restart) leaves the tab's agent indicator lit until the session exits. Churn receipts: serve_connection 33 commits, on_welcome 20, supervise_connection 16; past fixes of this class include 99affb79 (stale agent consent prompts), 2b73f0c9 (stale Beads boards), 7d4a9e5d (reconnect delay marker), and the comment at main.rs:18045 ('Capabilities belong to this connection. Reset before Hello so ... cannot reuse a newer server's answer').

**Why it matters**

Every new server-pushed state added to `Shared` needs its author to remember a reconnect reset in the right one of six places; forgetting is silent and only shows after a hot upgrade or tear. The remote path already had to add its own second reset list two days after it landed.

**What the auditor ruled out**

Checked that SessionList reseeds `ai`, `chrome_metadata`, tabs and attached (it does; those are fine). Checked the server for an activity replay on connect (none). For agent_prompt/clipboard/lan/mirror_feeds I verified only that the client never resets them locally; whether the server re-sends or withdraws them across a handoff was not verified (handoff.rs carries no prompt state).

**Proposed change**

Group the per-connection fields into one `ConnectionScoped` struct inside `Shared` (negotiated caps: pi_provider, workspace_transfer, workspace_move, tab_transfer; server-owned edge state: agent_activity, agent_prompt, clipboard pending, lan approvals, mirror_feeds) with a single `fn begin_connection(&self, sink: &IpcSink)` called at the top of `serve_connection` and a single `fn end_connection(&self)` replacing the tail of serve_connection plus `connection_ended`'s transfer/move calls. `Recovery::retire` then calls the same function. Step 1 can be just the two functions with the existing fields left in place.

**Pinned by**

Existing: remote_connection/tests.rs (`a_dropped_stream_rejoins_the_assigned_window_and_a_sever_stops_retries`), main.rs `serve_connection_lost_create_ack_reconnect_keeps_only_proven_origin`, `agent_activity_transitions_follow_the_server_owned_dwell_state`. Needed: a serve_connection test that sets agent activity, ends the stream, reconnects, and asserts the set is empty.

**Enables / depends on**

Shrinks on_welcome and serve_connection; makes the ReaderCtx/Published cell finding easier to apply.

**Reviewer: what was re-checked**

The scatter is real: capability and session-control resets at main.rs:18045-18052; teardown at 18127-18130; connection_ended at 17831-17842 (transfers/moves); on_welcome at 21228-21261 (ci.begin_replay, session controls, four caps, share self id, clipboard gating, beads panels/boards); Recovery::retire at remote_connection.rs:85-94 (clipboard + agent_prompt, remote only); attempt at 155-161 (RemoteChrome::new, reset_remote_outbox). The agent_activity defect is verified: the client set is touched only at main.rs:18802-18812 (edges) and 19738 (session exit); the server forwarder (ipc_server.rs:15539-15573) sends edges only; AgentActivityTracker::acquire (activity.rs:77-96) emits `true` only on the first lease; rebroadcast_active has exactly two call sites (ipc_server.rs:8169, 8899), both workspace moves; protocol.rs has no activity field on Welcome/SessionInfo. So an edge emitted while this window is disconnected is lost in either direction. Churn numbers match xray (serve_connection 33, on_welcome 20, supervise_connection 16) and the cited fix commits exist. What is not established: that agent_prompt, clipboard, lan approvals, mirror_feeds or find actually go stale on a local reconnect (neither the auditor nor I traced the server's re-send/withdraw behaviour), so the demonstrated defect is one cosmetic tab indicator.

**Reviewer: corrections**

(1) 'The remote path had to add its own second reset list two days after it landed' is wrong: Recovery::retire is present in the file's first commit (27162b8c, 2026-12-21, which created remote_connection.rs); 872925f5 did not touch it. (2) The staleness is bidirectional: a lease taken while disconnected never lights the indicator either. (3) The proposed pinning test ('reconnect, assert the set is empty') encodes a wrong fix: clearing client-side without a server replay turns a stuck-on indicator into a stuck-off one for an agent that still holds its lease across an outbound tear to the same server.

**Reviewer: assessment of the proposal**

A single begin_connection/end_connection pair can absorb only part of the list, because the sites differ in timing for real reasons: caps must reset before Hello; the on_welcome items need the Welcome payload; connection_ended is gated on connected.swap and its bool is consumed by both supervisors as 'was established' (main.rs:17777, remote_connection.rs:189), and for remote windows `connected` is only set by LinkWatch::monitor after the first probe (remote_connection.rs:325), so folding transfers/moves.disconnected() into an unconditional end_connection changes when they fire; Recovery::retire must run after reset_remote_outbox. Realistic scope: (a) step 1 as proposed, two functions with fields left in place, covering 18045-18052 and 18127-18130 plus the transfer/move calls while keeping connection_ended's return value; (b) fix agent_activity properly on the server side: replay active sessions for the window after its SessionList (rebroadcast_active already exists) and have the client clear the set at the first SessionList of each connection. The ConnectionScoped struct itself is optional and only pays off combined with finding 4.

## client-ipc-shared-cell-4: `ReaderCtx` hand-mirrors 37 `Shared` fields, and the mutate-then-bump and poison policies are re-written at every lock site

- **Lane:** maintainability (change amplification / duplicated source of truth)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/main.rs:839 (struct Shared, 43 fields)`
- `crates/scribe-client/src/main.rs:16536 (prepare_window_backend initialiser)`
- `crates/scribe-client/src/main.rs:18138 (reader_ctx: 37 Arc::clone lines)`
- `crates/scribe-client/src/main.rs:18648 (struct ReaderCtx)`
- `crates/scribe-client/src/main.rs:18781 (update_ai_chrome and six siblings through 18981)`
- `crates/scribe-client/src/main.rs:760 (RedrawSignal)`
- `crates/scribe-client/src/main.rs:19778 (on_session_exited: explicit bump added after a missed repaint)`
- `crates/scribe-client/src/ipc_bridge.rs:444 (lock_inbound: the into_inner policy already chosen here)`

**Evidence**

`Shared` derives Clone and every field is an Arc or Copy, yet `ReaderCtx` re-declares 37 of them and `reader_ctx` clones each by name. `git log -S'Arc::clone(&ctx.shared.'` lists 21 commits that edited that table, one per feature (agent activity, CI bars, Beads, Pi, workspace transfer, remote). Commit 1ceae9d5 ('show agent activity on tabs') shows the shape: Shared decl, init, ReaderCtx decl, reader_ctx clone, a new lock/mutate/bump wrapper, an exit hook, a dispatch arm, a render read, plus the reachability baseline. Seven `update_*` wrappers are the same five lines with a different field. main.rs has 352 `.lock()` calls: about 62 `if let Ok(g) = x.lock()`, 60 `let Ok(g) = x.lock() else`, 136 `.lock().is_ok_and/ok()/map_or/map(..)`, 2 `into_inner`; three poison policies coexist (warn and skip, silent default, recover), and one path returns Err (request_initial_session). Redraw is a hand-written `generation.bump()` after each mutation (40 calls); 49cd57d6 fixed a missed one ('bumps the redraw generation so a background tab's exit repaints immediately').

**Why it matters**

Each new piece of reader-to-view state costs four mechanical edits spread over 2,000 lines before any behaviour is written, and its author must also pick a poison fallback and remember the bump. A forgotten bump shows as UI that updates only on the next unrelated wake.

**What the auditor ruled out**

Looked for a reason ReaderCtx narrows access: it omits only remote_target, connected, reclaim, ci_owner_controls, process_shutdown, notification_focus, and no comment or lat.md entry claims that as an encapsulation boundary. Checked lock ordering for a reason to keep locks separate: nested holds are rare and consistent (see examined list), so a wrapper type does not change ordering. tools/check-reachability.sh reads only `server_message_variant` and `dispatch_server_message` bodies, which do not move.

**Proposed change**

Step 1 (S, mechanical): `struct ReaderCtx { shared: Shared, is_remote, fan_out_other_windows, out_tx, in_tx, sink }` with `impl Deref<Target = Shared> for ReaderCtx`, so all `ctx.panes`-style call sites compile unchanged; delete the 37 fields and clone lines. Step 2 (M, incremental): `struct Published<T> { value: Mutex<T>, redraw: Arc<RedrawSignal> }` with `update(|&mut T| -> R)` (bumps) and `read(|&T| -> R)`, both recovering poison with `into_inner` as ipc_bridge already does; convert the seven chrome stores first and delete the `update_*` wrappers, then migrate GPUI-side sites store by store.

**Pinned by**

Step 1 is type-only; the three reader_ctx-based tests (main.rs:22085, 22160, 22348) and all dispatch tests cover it. Step 2: existing chrome tests (lan/tests.rs, remote_chrome/tests.rs, update, share) plus one new test that `Published::update` bumps the generation.

**Enables / depends on**

Prerequisite-free; makes the connection-scoped grouping a field move instead of a 4-place edit.

**Reviewer: what was re-checked**

Counted myself: Shared (main.rs:838-1002, #[derive(Clone)]) has 43 fields, matching the 43-line initialiser at 16536-16585; ReaderCtx (18648-18737) re-declares 37 of them plus is_remote, fan_out_other_windows, out_tx, in_tx, sink; reader_ctx (18138-18183) is 37 Arc::clone lines (18142-18178). The six omitted fields are remote_target, connected, reclaim, ci_owner_controls, process_shutdown, notification_focus; no comment or lat.md entry presents that as an encapsulation boundary, and IpcThread already holds the full Shared. `git log -S'Arc::clone(&ctx.shared.'` returns 21 commits; xray lists reader_ctx at 16 commits. Seven update_* wrappers at 18781-18972 are the same lock/mutate/drop/bump body (update_ai_chrome adds advance_wall_clock). Lock-policy counts reproduce: 352 `.lock()` in the file, 62 `if let Ok(..) = ..lock()`, 60 `let Ok(..) = ..lock() else`, 136 chained is_ok_and/ok/map forms, 2 into_inner. 49cd57d6 did add the explicit bump at 19778-19780. tools/check-reachability.sh:248-257 only regexes ServerMessage::(\w+) inside the bodies of server_message_variant and dispatch_server_message, so the ratchet is untouched. Three tests build the context through reader_ctx (22085, 22160, 22348); none construct ReaderCtx literally.

**Reviewer: corrections**

(1) 352 `.lock()` is the whole file including the test module; production (before line 21737) is 308. (2) I count 38 lines with generation.bump(), not 40. (3) behavior_preserving=true holds for Step 1 only. Step 2 changes behaviour: it replaces skip-on-poison with recover-on-poison at every converted site, and an unconditional bump inside Published::update differs from sites that bump conditionally (on_agent_activity bumps only when the set changed, main.rs:18807-18811) or do extra work under the lock (update_ai_chrome's advance_wall_clock).

**Reviewer: assessment of the proposal**

Step 1 works and is nearly free: ReaderCtx { shared: ctx.shared.clone(), is_remote, fan_out_other_windows, out_tx, in_tx, sink }. No field-name collision between the five own fields and Shared, so Deref<Target=Shared> keeps every `ctx.panes` site compiling; an explicit `ctx.shared.x` rewrite is the alternative if Deref on a non-pointer type is disliked. No lifetime change, since IpcThread already keeps the same Arcs alive. It removes two of the four mechanical edits per new reader-visible state. Step 2 (Published<T>) should be treated as a separate, optional, behaviour-changing proposal: the seven wrappers already centralise the pattern for the reader side, many GPUI-side reads span two mutexes, and a blanket into_inner policy is a decision, not a refactor. If pursued, make the bump opt-in (update returns whether to bump) and convert only the seven chrome stores.

## client-ipc-backend-before-window-5: The bootstrap window and `open_new_window` start the IPC backend before the platform window exists; an open failure leaves a headless singleton holder or an orphan server window with a live shell

- **Lane:** stability (lifecycle / must-call-X-before-Y)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/main.rs:17379 (main: start_window_backend before run_terminal_app)`
- `crates/scribe-client/src/main.rs:17185 (run_terminal_app: open_window None is ignored)`
- `crates/scribe-client/src/main.rs:17631 (open_window: Err -> log, None)`
- `crates/scribe-client/src/main.rs:7847 (TerminalView::open_new_window: start_window_backend then open_window)`
- `crates/scribe-client/src/main.rs:16510 (prepare_window_backend doc stating the hazard)`
- `crates/scribe-client/src/main.rs:17500 (open_claimed_window: the correct prepare -> open -> launch order)`
- `crates/scribe-client/src/main.rs:6742 (finish_exit: the only cx.quit path, needs a view)`

**Evidence**

`PreparedWindowBackend` was introduced so that 'an open failure leaves the server window unconnected and recoverable', but only `open_claimed_window` uses it. `main` launches the thread first; the backend connects, sends Hello and, with `initial_session: true`, creates a login shell on the first SessionList. If `cx.open_window` then returns Err, `run_terminal_app` continues into the GPUI run loop with no window. Quit is only reachable through a view's `finish_exit`, and no `on_window_closed`/empty-window quit handler exists, so the process stays alive holding the terminal singleton socket. Every later launch takes the `AlreadyRunning` branch, sends focus to a window that does not exist, and exits 0. `open_new_window` has the same order: on failure it returns false but its backend keeps a new server window connected with a freshly created shell and supervises it forever.

**Why it matters**

Window creation fails (GPU/surface bring-up; the repo ships `--vulkan-probe` because that class is real) -> headless client that blocks all further launches until killed, plus a server window that looks connected and is therefore not offered for restore.

**What the auditor ruled out**

Read the doc comment on prepare_window_backend (it describes exactly this and fixes it for claimed windows only). Confirmed open_window maps Err to None and that neither caller reacts beyond a bool. Did not verify under which platform conditions the pinned GPUI returns Err rather than aborting, so likelihood is an estimate.

**Proposed change**

In `main` and `open_new_window` call `prepare_window_backend`, then `open_window`, and `prepared.launch()` only on success (the existing `open_claimed_window` shape; extract it as `open_window_with_backend(cx, terminal_size, WindowBackend, ColdStart) -> Option<WindowHandle>`). In `run_terminal_app`, when the bootstrap open returns None, log, report the pending action completion as Failed and `cx.quit()` so the singleton is released and the exit code can be FAILURE.

**Pinned by**

No existing test covers open failure. Needed: a unit test on the extracted helper with a failing open closure asserting the IPC thread was not launched (PreparedWindowBackend::launch not called).

**Enables / depends on**

Removes start_window_backend entirely (one fewer path to keep in step).

**Reviewer: what was re-checked**

main.rs:17379-17397 calls start_window_backend (16605-16610, which launches the IPC thread immediately) and only then run_terminal_app; run_terminal_app (17185-17190) ignores a None from open_window apart from skipping the Quit handler; open_window (17630-17636) maps Err to a log line and None; main returns ExitCode::SUCCESS unconditionally at 17401. open_new_window (7847-7872) has the same start-then-open order with initial_session: true. Only open_claimed_window (17500-17520) uses prepare -> open -> launch, and the doc at 16510-16514 states the hazard for 'dynamic claimed windows' only. I checked the pinned GPUI (zed rev f96212f, crates/gpui/src/app.rs): open_window returns Err and removes the slot at 1244-1246, and the quit-on-empty logic at 1763-1770 runs only in the window-removal path, so a window that never opened does not trigger a quit; the only cx.quit() in the terminal flow is finish_exit (main.rs:6755), which needs a view. drive_terminal_focus (16889-16907) just reports activated=false when there is no window. No test covers open failure; nothing in specs/017 or lat.md dispositions it.

**Reviewer: corrections**

(1) I verified that a second launch returns SUCCESS on AlreadyRunning (17344-17347) and that the owner answers activation with false, but did not trace the launcher's handling of an UnavailableWindow rejection, so 'every later launch silently exits 0' is likely but not fully traced. (2) The bootstrap ordering has a real benefit the finding does not mention: lat.md/client.md:985 measures 610-751 ms of GPU bring-up inside cx.open_window, and the InitialSessionBootstrap doc (main.rs:897-899) relies on the first SessionList arriving before GPUI builds the view; starting the backend first overlaps connect, Hello, SessionList and first-shell creation with that bring-up.

**Reviewer: assessment of the proposal**

Split the two call sites. For open_new_window the open_claimed_window shape is correct and cheap (no GPU bring-up on a second window); make sure the dropped PreparedWindowBackend's initial_action_completion is reported Failed rather than silently dropped. For the bootstrap, do NOT reorder to prepare -> open -> launch: that serialises the IPC handshake and first-shell spawn behind ~0.6-0.75 s of GPU bring-up and regresses time-to-first-prompt. The smaller fix with the same safety payoff is failure handling only: when the bootstrap open_window returns None, mark the window lifecycle closed so supervise_connection stops (it already checks window_closed at 17769), call cx.quit(), and return ExitCode::FAILURE from main (needs a flag out of run_terminal_app). The shell the backend may already have created is left in an unconnected server window, which the existing restore offer recovers. Consequently start_window_backend stays for the bootstrap and cannot be deleted as the finding's 'enables' claims.

## client-ipc-status-dead-channel-6: `Shared.status` is written from 28 call sites and read by nothing, while comments and five lat.md paragraphs still treat it as on-screen feedback

- **Lane:** maintainability (dead weight / duplicated source of truth (docs vs code))
- **Reviewer verdict:** Partially confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 3/5, confidence 5/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/main.rs:21723 (set_status: 'deliberately not rendered anywhere')`
- `crates/scribe-client/src/main.rs:851 (Shared.status doc: 'shown in the existing window status bar')`
- `crates/scribe-client/src/main.rs:17719 (OUTBOUND_TEAR_REASON doc: 'the phrasing the status strip shows')`
- `crates/scribe-client/src/main.rs:17796 (supervise_connection: 'the fact that has to be on screen')`
- `crates/scribe-client/src/main.rs:14068 (report_refused_input: 'Logging it is not enough: the status bar is a live region')`
- `crates/scribe-client/src/main.rs:4788 (move_tab_to_new_window user feedback)`
- `crates/scribe-client/src/main.rs:20639 (on_server_error)`
- `crates/scribe-client/src/main.rs:17955 (publish_lan_status)`
- `crates/scribe-client/src/main.rs:18950 (update_lan_chrome_and_status, update_remote_chrome_and_status)`
- `crates/scribe-client/src/status_bar.rs:202 (StatusBarData: no message field)`

**Evidence**

Commit 5c1be770 (2026-08-07) removed `status_message` from the status bar and left `set_status` as a WARN log plus a mutex write and a redraw bump. `grep` finds no reader of `shared.status` in the crate. Since then the write side kept growing: 28 `set_status` calls, `publish_lan_status` with a `publish` flag, two `*_and_status` helpers, and `status_line()` on LanChrome and RemoteChrome whose only consumer is this dead string. Every call, including the eight that pass an empty string to 'clear', bumps the redraw generation. lat.md/client.md:4591 documents the non-rendering, but lines 887, 889, 1083, 1135 and 1151 of the same file and the comments listed above say the opposite. Calls that are answers to a direct user action or a server refusal therefore vanish: 'This is the window's only tab', 'Tab move is unavailable until window geometry is ready', 'A restored window could not open; restart Scribe to retry', 'input refused: ...', every server `Error { message }`, and the stale-project Beads write result.

**Why it matters**

New error paths are written against an API that looks like a user surface and is not, so their authors believe the failure is reported. The next person to diagnose 'the action did nothing' has to discover the channel is log-only. The LAN/remote status-line logic is maintained and unit-tested for an output nobody sees.

**What the auditor ruled out**

lat.md/client.md:4591 confirms hiding transient plumbing messages is intended, so I am not reporting 'messages are hidden' as a defect. What remains is the dead mutex, the redundant redraws, the contradictory docs, and the user-action feedback subset that 4591's rationale ('internal plumbing noise') does not cover. Checked tests: none read the string.

**Proposed change**

Replace `status: Arc<Mutex<String>>` and `set_status(status, generation, msg)` with `fn log_window_status(msg: &str)` (the tracing call only) and keep an explicit `generation.bump()` at the call sites that relied on the side effect (on_session_exited's comment shows at least one does). Delete `publish_lan_status`'s publish flag and the two `*_and_status` helpers, or keep `status_line()` only if a consumer is added. Separately, as a product decision, route the six user-action messages through the existing `push_toast` via a parked `notices: Vec<String>` slot (same pattern as `bells`). Fix the five lat.md paragraphs and the listed comments.

**Pinned by**

lan/tests.rs and remote_chrome/tests.rs pin `status_line()` text; no test pins the shared string. A compile after removing the field is the main check; add one test that a refused tab move produces a toast if the product change is taken.

**Enables / depends on**

Removes one mirrored field and three helpers ahead of the ReaderCtx/Published change.

**Reviewer: what was re-checked**

set_status (main.rs:21723-21734) logs at WARN, writes the mutex and bumps; its own comment says the string is 'deliberately not rendered anywhere'. Grep for readers finds only the write at 21730 and the Arc::clone at 18144; status_bar.rs has no message field. Stale comments confirmed at main.rs:849-850 ('shown in the existing window status bar'), 14068-14075 ('Logging it is not enough: the status bar is a live region'), 17719-17724, 17796-17798, 20638, 20812. lat.md/client.md:4591 documents the non-rendering ('the string is otherwise unread'), while lines 887, 889, 1083, 1135 and 1151 of the same file still describe the status line as an on-screen surface. However, hiding these messages is a documented and test-pinned decision: status_bar.rs:1706 `pane_feedback_stays_out_of_the_window_status_bar` and lat.md/test.md:7354-7356. So the 'messages vanish' half is by design; what stands is the dead mutex, the two *_and_status helpers and publish flag feeding it, and the contradictory comments/docs.

**Reviewer: corrections**

(1) There are 27 call sites plus the definition (28 grep hits), all in main.rs. (2) Literal empty-string clears are four (17894, 21057, 21077, 21135), plus publish_lan_status's unwrap_or_default path (three callers, one always publish=false); 'eight' is not reproducible. (3) The user-action subset is real (4788-4799, 4860-4876, 6797-6852, 10135-10170, 14076), but routing it to toasts is a product decision that the pinned test and lat.md currently argue against for at least 'input refused'; it should not ride along with the cleanup.

**Reviewer: assessment of the proposal**

The cleanup works, and the safest form is narrower than proposed: keep one function with the bump inside it, e.g. `fn log_window_status(generation: &RedrawSignal, message: &str)` that logs when non-empty and always bumps. That preserves today's behaviour exactly at all 27 sites without auditing which callers depend on the redraw side effect (on_session_exited at 19775-19780 shows some do). Then delete `status` from Shared, ReaderCtx, reader_ctx and prepare_window_backend, and collapse update_lan_chrome_and_status / update_remote_chrome_and_status and the publish flag only if status_line() is kept purely for logging; status_line() lives in lib modules with their own tests and can stay. Update the five lat.md paragraphs and the listed comments and run `lat check`. Low payoff, but it removes a misleading API in the most-edited file and one mirrored field ahead of finding 4.

## client-ipc-connection-end-7: A connection's outcome is `Result<(), String>`, so the supervisors rebuild the reason from six shared flags and the remote reader uses error strings as control flow

- **Lane:** maintainability (error design / state machine in conventions)
- **Reviewer verdict:** Partially confirmed; value 2/5; effort M; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 3/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/main.rs:17736 (supervise_connection)`
- `crates/scribe-client/src/main.rs:17820 (redial_for_reclaim)`
- `crates/scribe-client/src/main.rs:17831 (connection_ended: connected.swap as 'was established')`
- `crates/scribe-client/src/main.rs:18009 (serve_connection -> Result<(), String>)`
- `crates/scribe-client/src/main.rs:19856 (run_reader: remote gate with first_session_list / resuming / restoring / displaced)`
- `crates/scribe-client/src/main.rs:19897 (Err("remote window is available to rejoin") used to force a redial)`
- `crates/scribe-client/src/remote_connection.rs:28 (enum Failure { Transport(String), .. })`
- `crates/scribe-client/src/remote_connection.rs:177 (supervise: Ok(()) means stop, Err means retry)`

**Evidence**

`serve_connection`, `run_reader`, `run_writer` and `dispatch_server_message` all return `Result<(), String>`. After each connection the local supervisor reads `lifecycle.window_closed()`, swaps `shared.connected` ('the Result alone cannot distinguish them from failed dial attempts', added by fix 7d4a9e5d), checks `shared.reclaim` plus a local `reclaiming` bool, and `out_rx.is_refusing()`. The remote supervisor additionally reads `remote.severed()` and wraps everything in `Failure::Transport(String)`. `Ok(())` from the reader means three different things (RemoteDisconnect, last PTY exited offline, window closed) and is terminal for remote but 'retry' for local. `run_reader` signals 'redial now' by returning an Err string and encodes the remote admission rules as an ordered list of match guards over four local bools. Churn: serve_connection 33 commits, supervise_connection 16; the remote path landed 2026-12-19 and took two fix commits on 12-21 (27162b8c, 872925f5) touching exactly this logic.

**Why it matters**

Adding a new way for a connection to end (for example the drain-stopped case, or a new server severance reason) means threading another flag through Shared and getting the order of flag checks right in two supervisors. The remote gate cannot be unit-tested without a DuplexStream handshake because it lives inside the read loop.

**What the auditor ruled out**

lat.md 'Server upgrade reconnect' and the 7d4a9e5d message explain the flag as a deliberate minimal fix, not as a preferred design. Checked that `Ok(())` in the local supervisor is in practice only reached after the window_closed early return, so there is no live bug here; this is a cost finding. Confidence is moderate because the benefit depends on how much more the remote state machine grows.

**Proposed change**

Introduce `enum ConnectionEnd { WindowClosed, Severed(LanRefusal), SessionsGone, Rejoin, WriterTorn, DialFailed(String), Io(String), Protocol(&'static str) }` returned by `serve_connection`/`run_reader`/`run_writer` (dial failures stay in `run_local_connection`). Supervisors match on it instead of reading `connected`/`severed`/`is_refusing`. Move the remote admission rules into `remote_connection::ReaderGate { resuming, restoring, displaced, first_list, occupancy }` with `fn admit(&mut self, &ServerMessage, adopted: Option<WindowId>, claim: Option<WindowId>) -> Gate { Dispatch, Skip, End(ConnectionEnd) }`, which is pure and unit-testable. `dispatch_server_message` keeps its body and name (the reachability script parses it).

**Pinned by**

remote_connection/tests.rs (all seven async tests), main.rs `serve_connection_lost_create_ack_reconnect_keeps_only_proven_origin`, ipc_bridge `a_write_that_never_completes_is_cancelled_by_the_cap` and `tear_discards_uncertain_input_and_reconnect_clears_pending_keys`. New: table tests for `ReaderGate::admit`.

**Enables / depends on**

Gives the drain-death fix a typed DrainStopped outcome; lets `shared.connected` go back to being only the status dot.

**Reviewer: what was re-checked**

Facts hold. serve_connection (main.rs:18009-18132), run_reader (19856-19949) and dispatch_server_message (19965-19971) all return Result<(), String>. Local supervisor (17762-17811) reconstructs the outcome from lifecycle.window_closed(), connection_ended's connected.swap (17831-17834, with the comment at 17773-17776 saying the Result alone cannot tell a live connection from a failed dial), redial_for_reclaim (17820-17829) and out_rx.is_refusing() (17799). Remote supervisor (remote_connection.rs:186-224) additionally reads remote.severed() and wraps the string in Failure::Transport; Ok(()) is terminal there (206) but 'log and retry' locally (17786). run_reader returns Ok(()) for three different reasons (19878 RemoteDisconnect, 19921 last PTY gone offline, 19946 window closed) and uses Err("remote window is available to rejoin") at 19897 as a redial request; the admission rules are ordered match guards over first_session_list/resuming/restoring/displaced (19874-19927). No live bug shown, as the auditor says; this is a cost finding whose payoff is speculative on further growth of the remote state machine, and its confidence of 3 is fair.

**Reviewer: corrections**

(1) remote_connection.rs was created by 27162b8c on 2026-12-21 and has exactly one later commit (872925f5, same day); I could not confirm 'landed 2026-12-19 and took two fix commits'. (2) The gate is not pure as described: its arms call on_remote_message, update_lifecycle, ctx.sink.reset_session_controls, watch.received_reply/inventory_received, arm ctx.initial_session, and await ctx.in_tx.wait_applied() (19877-19924), so an extracted `admit` must return an action list, not just Dispatch/Skip/End. (3) The 'rejoin' Err currently flows through Failure::Transport into settled() and the attempt counter/backoff (remote_connection.rs:208-214); a typed Rejoin must map to the same path to stay behaviour-preserving.

**Reviewer: assessment of the proposal**

A full ConnectionEnd replacing every Result<(), String> is larger than M: dispatch_server_message and its on_* handlers contain many `map_err(|e| e.to_string())?` sites that would all need a conversion. Smaller change with most of the payoff: leave Err(String) for I/O and protocol failures and type only the success side, `Result<ReaderEnd, String>` with ReaderEnd { WindowClosed, Severed, SessionsGone, Rejoin }, so the three overloaded Ok(()) cases and the string-as-control-flow rejoin become explicit; the serve_connection select! (18122-18126) then maps writer/monitor completions into the same enum. The ReaderGate extraction is worthwhile for testability but should be a second step and needs an effect enum. Coverage is thin for a 'behaviour-preserving' claim: remote_connection/tests.rs has six scenario tests and the local supervise loop has essentially one (serve_connection_lost_create_ack_reconnect_keeps_only_proven_origin), so add table tests for the gate before moving it. Given the code is days old and still being fixed, doing this now risks merge churn; pair it with the drain-death fix if that needs a typed outcome.

## Examined and found sound

- Lock ordering: nested holds are few and consistent (resolve_batch_panes attached -> panes; apply_batch pane stream -> attached -> prompt_marks; dispatch_share_message attached -> deferred_grids; reset_remote_outbox pending_creates -> outbound, documented). GPUI-side sites I read (detach_session, adopt_session, stream_session, sync_launch_bindings) take Shared locks one at a time or in ai -> chrome_metadata order with no reverse holder found.
- `if let Ok(g) = x.lock()` skipping work: poison is the only way to hit the else branch, and a GPUI-thread panic ends the process, so half-applied state is only reachable after an IPC-side panic (covered by the drain-death finding). The cost is the scattered policy, not a live bug.
- ipc_bridge.rs bounded queues: inbound coalesce-then-drop with per-pane RequestSnapshot resync, outbound refuse-newest plus tear, poison recovered with into_inner, cancellation points documented and tested. No unbounded channel on the pane path.
- serve_connection select!: the framed read is only cancelled together with its stream; run_writer requeues non-input frames on its own exits. A frame in hand when the reader arm wins is dropped, but that is the same at-most-once class as 'written but never read', which invalidate_pending_create_origin and discard_connection_input already assume.
- write_or_tear and OutboundTear::wait: notify_one permit semantics are used correctly for the check-then-await gap.
- Family handlers re-matching ServerMessage with an `other => unhandled_server_message` arm: I compared all 13 families' outer or-patterns with their inner arms and they agree today; a drift is counted and warned, and the outer table is ratcheted by tools/check-reachability.sh. Real but modest cost, already mitigated.
- Duplicate variant-name tables (main.rs server_message_variant, lan_dial::server_message_name): the first is the ratchet's compile-time anchor, the second exists to avoid Debug-printing key material. Intentional.
- remote_connection::LinkWatch and ProgressReader: never cancel a partial frame, wall-clock gap only shortens the probe, last_read recovered on poison.
- session_lifecycle::decode_replay_off_thread: a panicked decode becomes a per-session error plus snapshot request; good pattern.
- IpcThread::window_claim falling back to the original claim on a poisoned lifecycle lock looked dangerous (bootstrap claim None could adopt another window), but poison there needs a GPUI panic (process gone) or an IPC-thread panic (no redial), so it is unreachable.
- TerminalFocusBroker: receipt-sequenced last-writer-wins with reserve-before-authenticate; small, tested, low churn.
- Blocking calls on the IPC runtime (load_config in the probes, platform_start_server, sysinfo in connected_server_staleness) only run while dialing, when no pane traffic exists.
- lib/bin split for this scope: ipc_bridge, session_lifecycle, sync_frames and remote_connection are bin modules because they use main.rs-private types; I found no logic duplicated across the lib/bin boundary that co-changes.

## Not covered

sync_frames.rs was only outlined (6 commits, self-contained splitter with tests), not read. server_lifecycle.rs was read for the connect/autostart path (lines 180-430) only; the cold-restart, relaunch and process-kill helpers (540-1245) and their `Result<_, String>` flow were not audited. In main.rs 16480-21737 I did not read launchd_command_exit (16612-16695), the terminal-singleton/focus-launch setup (17069-17138), or the paint helpers interleaved at 19012-19500 (board grip, tab bridge, pane card), which are outside the IPC lens. Inline tests after 21737 were only grepped for names. GPUI-side consumers of `Shared` were spot-checked (about ten sites), not exhaustively traced, so the lock-ordering statement is a sample plus grep, not a proof. Server behaviour across a handoff for agent prompts, clipboard prompts, LAN approvals and mirror feeds was not verified; only the agent-activity case was checked on both sides. Nothing was compiled or run (read-only audit), so the failure scenarios are derived from code reading. The .beads directory here holds only interactions.jsonl, so 'already tracked' could not be checked against an issue list.
