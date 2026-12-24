# Audit findings: client-remote-share

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Remote/LAN/share is split between small, well-tested lib modules and the glue that lives in main.rs.

Lib (pure state, own tests): remote.rs (RemoteConnect picker with a Stage enum; ReconnectOverlay; refusal copy), remote_picker.rs (GPUI overlay shared by picker and recovery), lan.rs (LanChrome: approval prompt parking, peers, env, this client's dial status and route), remote_chrome.rs (RemoteChrome: tailnet peers/env, displaced, severed, automation action queue), lan_dial.rs (LanDialer: identity from local server, TCP + mutual TLS, LanHello handshake), remote_dial.rs (env-var contract, reopen records, transient local request), lan_approval.rs, lost_control.rs, share.rs, share_join.rs.

Bin (main.rs children): remote_connection.rs (supervise/attempt retry loop, Recovery prompt as Mutex+oneshot, LinkWatch watchdog, ProgressReader, Occupancy), mirror_window.rs, mirror_size.rs.

Glue in main.rs: RemoteTarget (780), Shared (839, about 40 Arc fields), supervise_connection (17736), dial_remote (17904), serve_connection (18009), run_reader remote gate (19856), on_remote_message/on_lan_message, probe_picker_windows (5011, 16175), spawn_remote_picker_client.

State ownership: one IPC thread per window (std thread + current-thread tokio); all cross-thread state is Arc<Mutex>/atomics in Shared, polled by the GPUI view via a redraw generation. A remote window is a separate process identified only by SCRIBE_* env vars. The remote link's phase is not one value: it is spread over supervise locals, run_reader locals, Shared atomics, LanChrome, RemoteChrome, Recovery, LinkWatch and the outbox admission state.

Platform files (x11_focus, native_window, notification_dispatcher, notifications, update) are stable since September and were only outlined.

## remote-link-outcome-1: A remote connection's outcome travels as Result<(), String> and supervise rebuilds the real reason from five side-channel flags

- **Lane:** maintainability (3 invariants in conventions / 5 error design (reconnect state machine))
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 4/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/remote_connection.rs:120-137 (settled)`
- `crates/scribe-client/src/remote_connection.rs:139-175 (attempt)`
- `crates/scribe-client/src/remote_connection.rs:177-225 (supervise)`
- `crates/scribe-client/src/remote_connection.rs:316-331 (LinkWatch::monitor)`
- `crates/scribe-client/src/main.rs:18009-18132 (serve_connection)`
- `crates/scribe-client/src/main.rs:19856-19949 (run_reader remote gate)`
- `crates/scribe-client/src/main.rs:17820-17842 (redial_for_reclaim, connection_ended)`
- `crates/scribe-client/src/main.rs:20387-20390 (request_initial_session calls finish_remote_restore)`
- `crates/scribe-client/src/ipc_bridge.rs:838-842,1382-1406 (OutboundAdmission, reset_remote_outbox, finish_remote_restore)`

**Evidence**

serve_connection and run_reader return Result<(), String>. On a remote link the reader ends the stream for seven different reasons: three Err strings (main.rs:19884 'unexpected remote window assignment', 19888 'frame arrived before Welcome', 19897 'remote window is available to rejoin') and three Ok returns (19878 severed, 19921 last PTY gone, 19946 window closed), plus watchdog and writer strings. attempt() maps every Err to Failure::Transport (remote_connection.rs:167). supervise then re-derives what happened from shared.connected (189), lifecycle.window_closed (195), shared.reclaim (198), RemoteChrome.severed (202) and only then the result (203-207). The reader gate is an order-sensitive guard chain over five locals (resuming, restoring, displaced, first_session_list, occupancy) and is only testable through two full-stack duplex tests. finish_remote_restore has two unrelated callers (remote_connection.rs:323 and main.rs:20389, the latter commented 'A manual retry may be the first successful dial'). Receipts: the feature landed 2026-12-19 (b3cff891) and took three fix commits in two days (27162b8c with +1178 lines in main.rs, 04f52aa2, 872925f5); remote_connection.rs has two commits, both fixes.

**Why it matters**

The deliberate 'rejoin now' signal is an Err(String), so it is logged as 'remote connection failed' and only redials because settled() happens to return None for Transport when established is true. established only becomes true after the first probe reply sets shared.connected. Narrow failure path read from the code: the first connection dies during restore (established still false); the user presses Enter; the host answers LostControl; the first WindowList already shows the window released, so the reader returns the rejoin Err before monitor stores connected; supervise shows the settled 'Can't reach <peer>' overlay for a window that is free, and a second manual Enter is needed. Any future change to retry policy for Transport silently changes rejoin, protocol violations and watchdog timeouts together.

**What the auditor ruled out**

Read lat.md/client.md 'Reconnect State Machine' (4321-4341): it documents the policy but not the string channel. Checked both callers of serve_connection (run_local_connection and attempt). Read remote_connection/tests.rs: a_dropped_stream_rejoins... covers rejoin only after an established first connection. Not in specs/017 or .beads. tools/check-reachability.sh parses only the body of dispatch_server_message, so the gate is not ratchet-tracked.

**Proposed change**

1) In remote_connection.rs add enum LinkEnd { Severed(LanRefusal), SessionsGone, WindowClosed, RejoinAvailable, Lost(String), Protocol(&'static str) }. 2) Move the pre-dispatch match from run_reader into struct RemoteGate { resuming, restoring, displaced, first_session_list, occupancy, claim } with fn admit(&mut self, adopted: bool, msg: &ServerMessage) -> Gate { Dispatch, Skip, WaitApplied, InventorySeen, End(LinkEnd) }; run_reader keeps the side effects. 3) Make serve_connection return Result<LinkEnd, String> for the remote transport (local keeps today's shape through a thin wrapper); supervise matches on LinkEnd, treats RejoinAvailable as an immediate plain redial that does not consume the retry budget, and stops reading RemoteChrome.severed. 4) Have monitor own the single finish_remote_restore call, or document why two are needed.

**Pinned by**

Existing: remote_connection/tests.rs (remote_retries_are_bounded_and_never_override_policy, retry_of_an_unacknowledged_first_shell_uses_the_new_inventory, a_dropped_stream_rejoins_the_assigned_window_and_a_sever_stops_retries, cancel_during_backoff_prevents_a_late_dial). New: table-driven unit tests for RemoteGate::admit, plus one for 'released on the first WindowList before established'. Only the rejoin classification changes behaviour.

**Enables / depends on**

Makes remote-conn-scoped-state-4 a mechanical follow-up; removes about 50 lines and five locals from main.rs run_reader.

**Reviewer: what was re-checked**

Re-read crates/scribe-client/src/remote_connection.rs:120-225,316-331 and main.rs:17820-17842, 18009-18132, 19856-19949, 20387-20390, ipc_bridge.rs:838-842,1382-1406. All structural claims hold. run_reader's remote gate returns three Err strings (main.rs:19884, 19888, 19897) and three Ok(()) (19878, 19921, 19946); attempt() flattens every Err into Failure::Transport (remote_connection.rs:167); supervise then reconstructs the cause from shared.connected via connection_ended (189), lifecycle.window_closed (195), shared.reclaim (198), RemoteChrome.severed (202) and only then the Result (203-207). The deliberate rejoin signal is an Err, so it is logged as 'remote connection failed' (208-210) and only redials because settled() returns None for Transport when established && attempt < 8 (133). The existing test a_dropped_stream_rejoins_the_assigned_window_and_a_sever_stops_retries (remote_connection/tests.rs:192-279) drives exactly that path through stale_owner_released, so the coupling is real and pinned, but only for established == true. The narrow failure path is consistent with the code: resuming comes from session_list_seen (main.rs:19867, latched at 20297), while established needs the first probe reply (remote_connection.rs:321-325), so a first link that dies between those points, followed by a manual retry that is displaced and released on its first WindowList, settles on settled_unreachable. Occupancy::released returns !window.connected on its first call (234-237). finish_remote_restore has two callers (remote_connection.rs:323, main.rs:20389). Nothing in lat.md/client.md:4321-4341, docs/solutions/runtime-errors/remote-window-stalls-under-backpressure.md, specs/017, specs/022 or .beads marks the string channel as deliberate or tracked. tools/check-reachability.sh only parses fn bodies of server_message_variant and dispatch_server_message (lines 251-256), so the gate is outside the ratchets.

**Reviewer: corrections**

The receipts are overstated. remote_connection.rs was created by 27162b8c (a 'fix:' commit, +296 lines), so 'two commits, both fixes' is literally true but the first is the file's birth. b3cff891 never touched the reconnect machine. 04f52aa2 changed 32 lines of main.rs for update-relaunch, not reconnect logic. 27162b8c's main.rs stat is 1178 changed lines (insertions plus deletions), not +1178. All three 'fix' commits are dated 2026-12-21, i.e. one day, not two. The reader ends a remote link for six gate reasons (three Err, three Ok), plus read, wait_applied, dispatch, writer and watchdog errors. The narrow failure path needs the stale seat to be released inside one Hello-to-ListWindows round trip, so its likelihood is low and its cost is one extra Enter.

**Reviewer: assessment of the proposal**

The typed outcome is sound and worth doing; two parts of the proposal need changing. (1) 'RejoinAvailable as an immediate plain redial that does not consume the retry budget' removes the only bound on that loop. A host that keeps answering WindowTakenOver then released would produce an unbounded hot loop of TLS dials with no backoff, and it contradicts the documented policy that only a previously usable window earns automatic retries (remote_connection.rs:118-119, lat.md/client.md:4325). Keep a delay and a cap, or count it against a separate small budget. (2) RemoteGate::admit is not as pure as described: the WindowList arm awaits ctx.in_tx.wait_applied() before clearing restoring (main.rs:19899-19902), and the empty-SessionList arm reads ctx.attached and has two different side effects (19918-19924), so the Gate enum needs more variants (quit on last PTY, arm initial shell) and an extra input. Smaller change with most of the payoff: add LinkEnd only, have run_reader return it for the remote transport, and let supervise match on it with RejoinAvailable mapped to today's retry behaviour. That is behaviour-preserving, pinned by the four existing remote_connection tests, and leaves the gate extraction as a follow-up. No ratchet impact as long as dispatch_server_message and server_message_variant stay in main.rs. lat.md/client.md 'Reconnect State Machine' must be updated and lat check run.

## remote-status-sink-2: Shared.status is write-only: the remote/LAN status-line pipeline and two pre-Hello probes feed a string nothing renders

- **Lane:** maintainability (9 dead weight / 1 duplicated source of truth (docs vs code))
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 5/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/main.rs:21723-21734 (set_status)`
- `crates/scribe-client/src/main.rs:849-851 (Shared.status doc)`
- `crates/scribe-client/src/main.rs:17955-17970 (publish_lan_status)`
- `crates/scribe-client/src/main.rs:18940-18981 (update_lan_chrome_and_status, update_remote_chrome_and_status)`
- `crates/scribe-client/src/main.rs:17851-17855,18192-18249 (probe_lan_env, probe_remote_env, adopt_*_surface)`
- `crates/scribe-client/src/main.rs:21047-21060,21128-21139 (LanEnv / RemoteEnv arms)`
- `crates/scribe-client/src/main.rs:17796-17808 ('has to be on screen' comment)`
- `crates/scribe-client/src/lan.rs:202-248 (status_line, dial_outcome_line, refusal_text)`
- `crates/scribe-client/src/remote_chrome.rs:189-201 (status_line)`
- `lat.md/client.md:1083,1135,1151`

**Evidence**

set_status says 'The status string is deliberately not rendered anywhere ... the log is their only user-reachable surface' (added in 5c1be770, 2026-08-07). An exhaustive grep of crates/scribe-client/src for status.lock() finds one site, inside set_status itself; every other mention passes the Arc along. Yet there are 27 set_status call sites in main.rs, each of which also bumps the redraw generation. LanChrome::status_line, RemoteChrome::status_line, dial_outcome_line, publish_lan_status and both update_*_and_status helpers exist only to feed it, with copy pinned by lan/tests.rs and remote_chrome/tests.rs. LanChrome::env() and RemoteChrome::env() have no production reader, so the LanEnv and RemoteEnv replies end in that same string. run_local_connection still makes two transient socket round trips and two load_config() reads before every local dial and redial to fetch them. Comments and lat.md describe a visible bar: main.rs:849 'shown in the existing window status bar', 17796 'that is the fact that has to be on screen', lan_dial.rs:59, lat.md/client.md:1083 and 1135.

**Why it matters**

New code keeps being written against a surface that does not exist. The December dial work added publish_lan_status and 'Waiting for approval on the peer…'; a first remote dial (attempt number 0) shows no Recovery overlay, so a window held at the host's approval gate is blank while the code believes it is saying so. 'input refused: outbound queue full' and 'stale scribe-server' likewise reach only the log. Every remote/LAN change pays for status copy, a publish flag and tests no user sees, and each call costs a repaint.

**What the auditor ruled out**

Read the set_status comment and the commit that added it: not rendering is intentional. Grepped all of scribe-client/src for any other reader of the field (none) and for callers of the two env() accessors (none). lat.md still documents a 'window status bar' carrying these lines, so the docs and code disagree. Not in specs/017 or .beads. Did not check whether e2e scripts grep the 'window status' log line, or whether the server treats ListLanPeers at connect as a subscription.

**Proposed change**

Pick one and make code and lat.md agree. Smallest (keep 'log only'): 1) replace set_status with fn log_window_status(message: &str) that only logs; delete Shared.status, ReaderCtx.status and the generation bump. 2) Delete publish_lan_status's publish flag and both status_line() methods (or keep them as log formatters named as such). 3) After confirming the server side, drop LocalProbes, probe_lan_env, probe_remote_env, adopt_*_surface and the env summaries. 4) Fix lat.md/client.md 1083/1135/1151 and the comments above. Alternative: render the string in the status bar, which is a product decision.

**Pinned by**

Existing lan/tests.rs and remote_chrome/tests.rs status_line tests would be deleted or renamed with the methods. No test reads Shared.status. Add a check that no e2e script depends on the 'window status' log line before removing anything from it.

**Enables / depends on**

Removes two of roughly 40 Shared/ReaderCtx fields and one Transport payload; forces a decision on where connection errors are shown.

**Reviewer: what was re-checked**

Re-read main.rs:21723-21734: set_status logs, stores the string and bumps the generation, with the comment 'deliberately not rendered anywhere'. Grep over crates/scribe-client/src finds exactly one status.lock() (main.rs:21730); every other use of Shared.status / ReaderCtx.status (fields at main.rs:851 and 18657) passes the Arc to set_status. There are 27 call sites, as claimed. LanChrome::status_line (lan.rs:204), RemoteChrome::status_line (remote_chrome.rs:192) and dial_outcome_line (lan.rs:227) are consumed only at main.rs:17967, 18953 and 18977, all of which feed set_status. The log-only design is documented and tested: lat.md/test.md:7354 'Pane feedback stays out of the window status bar' and status_bar.rs:1706-1718. The contradicting text is real: main.rs:849 ('shown in the existing window status bar'), 17796-17798 ('has to be on screen'), 20998, lan_dial.rs:59-60, lat.md/client.md:1083, 1135, 1151 and lat.md/architecture.md:361. A first remote dial shows no overlay (remote_connection.rs:146, number > 0 only), and LanChrome::dial() has no production reader, so 'Waiting for approval on the peer…' (main.rs:17935) reaches only the log. probe_lan_env and probe_remote_env (main.rs:18192-18236) each call load_config() and open a transient socket before every local dial and redial (17852-17855). Not in specs/017, specs/022 or .beads.

**Reviewer: corrections**

LanChrome::env() and RemoteChrome::env() have zero callers anywhere, tests included, not merely no production reader. lat.md is internally inconsistent rather than uniformly wrong: test.md:7354 already states the log-only rule. The claim 'each call costs a repaint' is true but the bump is not pure waste (see assessment). The auditor's unchecked item resolves as follows: no e2e script greps the 'window status' line, but tests/e2e/visual/lan-approval.sh:240-242 and tests/e2e/visual/remote-control.sh:294-296 do grep the 'server LAN environment', 'server LAN peer list', 'server tailnet environment' and 'server tailnet peer list' startup log lines that the probes produce.

**Reviewer: assessment of the proposal**

Steps 1, 2 and 4 work, with one trap: do not delete the generation bump. On a local disconnect, connection_ended (main.rs:17831-17842) clears shared.connected but only bumps when a workspace transfer or move was torn; the repaint that turns the status-bar connection dot red comes from set_status at 17808. The same applies at 17888-17897 and likely other sites. Keep the bump in the replacement logger, or move explicit bumps to the state changes first. Step 3 is not the small cleanup it looks like. It removes the log lines two visual e2e scripts assert on. It removes the only startup request for the peer lists (adopt_lan_surface / adopt_remote_surface gate list_lan_peers / list_remote_peers at 18212 and 18246; the picker re-requests at 4906-4909, so the picker itself survives). It changes parity-inventory.md rows 139, 148, 251 and 259, which name main.rs::probe_remote_env, probe_lan_env and set_env. If the LanEnv / RemoteEnv routing arms were dropped from dispatch_server_message (main.rs:20173, 20214), tools/check-reachability.sh would report two newly unhandled ServerMessage variants and fail. Treat step 3 as a separate change that keeps the routing arms. The status_line tests carry @lat anchors (lan/tests.rs:81,105; remote_chrome/tests.rs:17,34), so deleting them needs matching lat.md/test.md edits and lat check. Whether to render the string instead is a product decision outside this audit.

## remote-dial-dup-3: Picker probe and window dial hand-assemble the same dial with different timeout, identity and error policy; local identity failures are reported as 'peer offline'

- **Lane:** stability (1 duplicated decision / 5 error design (lan_dial vs remote dial paths))
- **Reviewer verdict:** Partially confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 2/5, Likelihood 3/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/main.rs:16175-16215 (probe_picker_windows)`
- `crates/scribe-client/src/main.rs:5011-5036 (150 s wrapper)`
- `crates/scribe-client/src/main.rs:17904-17949 (dial_remote)`
- `crates/scribe-client/src/remote_connection.rs:36-47 (await_approval)`
- `crates/scribe-client/src/lan_dial.rs:59-77 (LanDialError)`
- `crates/scribe-client/src/lan_dial.rs:108-151 (LanDialer, build, connect)`
- `crates/scribe-client/src/lan_dial.rs:293-308 (fetch_dial_identity)`
- `crates/scribe-client/src/remote_dial.rs:256-269 (transient_local_request)`
- `crates/scribe-client/src/main.rs:17354-17357,17406-17415 (reopen_remote_windows)`
- `crates/scribe-client/src/remote.rs:988-997 (connection_failure_lines)`

**Evidence**

Both paths run LanDialer::build, then connect, then handshake(local_device_name(), on_pending), but differ. dial_remote wraps the handshake in await_approval (10 s preamble, 130 s approval), checks the peer DeviceId and logs errors. The picker uses dialer.connect(), which discards the DeviceId, has only a 150 s outer timeout, and drops both the build and connect errors with 'let Ok(..) else' and no log line. LanDialer's doc says 'Built once per client process and reused for the life of the dial', but both callers build a fresh one per attempt, so every retry (up to 8) asks the local server for the private key again over a transient socket that has no autostart. LanDialError is a String plus one bool, so 'local server unreachable' and 'no device identity' (keyring or state-dir failure, scribe-server ipc_server.rs:5566-5584) are indistinguishable from 'peer unreachable'. Both UIs then show 'Can't reach <peer> — it may be offline…'. 27162b8c added the identity check and await_approval to the window path only.

**Why it matters**

Three triggers read from the code. (a) Keyring locked or local server down: the picker says the peer is offline and logs nothing. (b) A remote window's reconnect depends on the local server being up at every attempt. (c) After an update, reopen_remote_windows spawns the children before the parent has connected to or autostarted the local server; if that server is cold, the child's first build fails with established=false, so it settles on 'Can't reach <peer>' and needs a manual Enter. In addition, a silent peer costs the picker 150 s versus 10 s in the window, and the identity the user saw in the picker is not bound to the window that opens, nor carried across update-reopen.

**What the auditor ruled out**

lan_dial.rs module docs explain why identity comes from the local server (macOS keychain ACL), which is sound; the per-attempt rebuild is not explained anywhere. NoServerPins is documented design (approval is owning-side), so the identity gap is reported as hardening, not a defect. lat.md/client.md:4383 covers dial_remote only. Whether the server is cold at relaunch depends on the update path (hot handoff keeps it up; the cold-restart-required path does not); I did not trace that path end to end.

**Proposed change**

1) In lan_dial.rs add enum DialFailure { LocalIdentity(String), Unreachable(String), PeerChanged, Refused(LanRefusal), Handshake, PreambleTimeout, ApprovalTimeout } and async fn admit(dialer, expected: Option<DeviceId>, on_pending) -> Result<(LanStream, DeviceId), DialFailure> that owns connect, handshake and the await_approval timeouts. 2) probe_picker_windows and dial_remote both call admit; the picker maps LocalIdentity to its own copy ('This machine's Scribe server isn't available') and logs. 3) Cache the dialer on RemoteTarget in a tokio::sync::OnceCell<LanDialer> so the documented 'built once' holds and redials stop depending on the local server. 4) Optional hardening: pass the picker's DeviceId to the child as SCRIBE_REMOTE_PEER and seed RemoteTarget.peer from it; is_remote_window_env already persists SCRIBE_REMOTE_* across reopen.

**Pinned by**

Existing lan_dial/tests.rs (handshake outcomes, check_peer_identity) and remote_connection/tests.rs. New: an admit() test over a duplex stream for the preamble timeout, and a picker mapping test for LocalIdentity versus Unreachable.

**Enables / depends on**

Gives remote-link-outcome-1 a typed dial failure to fold into Failure; removes about 40 duplicated lines from main.rs.

**Reviewer: what was re-checked**

Re-read main.rs:5011-5036, 16175-16215, 17904-17949, lan_dial.rs:59-186, 293-322, remote_dial.rs:256-269, remote.rs:346-361, 988-997 and remote_connection.rs:36-47. Both paths do LanDialer::build, then connect, then handshake(local_device_name(), on_pending). The window path uses connect_to_peer(expected) with a pinned DeviceId in RemoteTarget.peer (main.rs:17919-17927) and await_approval (10 s preamble, 130 s approval). The picker uses dialer.connect(), which discards the DeviceId (lan_dial.rs:149-151), relies on a 150 s outer timeout, and drops both the build and connect errors with let-else and no log line (main.rs:16180-16185). LanDialer is rebuilt on every attempt (main.rs:17916 inside the per-attempt dial closure) despite the 'Built once per client process' doc (lan_dial.rs:108-109), and each build calls transient_local_request, a bare UnixStream::connect with a 3 s timeout and no autostart (remote_dial.rs:256-269). LanDialError is a String plus one bool (lan_dial.rs:62-65), so a local identity failure (scribe-server ipc_server.rs:5562-5584 answers available = false on any keyring or state-dir error) maps to ConnectionFailure in the picker and Failure::Transport in the window, and both render connection_failure_lines 'Can't reach <peer>'. git show 27162b8c confirms connect_to_peer, check_peer_identity and await_approval were added for the window path only. Not partially refuted on facts; the downgrade is for the triggers and the proposal.

**Reviewer: corrections**

The 150 s picker bound is commented as deliberate ('Allow the host's two-minute device approval hold, but bound silent peers', main.rs:5014), and the picker dial is cancellable by Back, so the 150 s versus 10 s difference is drift, not an oversight with user-visible harm. In the window path the local-identity error is logged (remote_connection.rs:208-210); only the picker is silent. Trigger (c) is speculative: the update path normally leaves the local server running (hot handoff, or an old server still up when a cold restart is required), and the auditor did not trace it. Trigger (b) is real but needs the local server to be down while a remote window is open. Trigger (a), a locked keyring reported as 'peer may be offline' with no client log, is the one concrete misdiagnosis.

**Reviewer: assessment of the proposal**

A seven-variant DialFailure plus a shared admit() is more than the evidence supports; only the LocalIdentity versus Unreachable split and the missing log line have a demonstrated cost. Caching the LanDialer in RemoteTarget conflicts with the stated rule at lan_dial.rs:289-292 that the fetched private key is never 'stored, or placed in shared state', and a cached identity would go stale if the local server regenerates it. That needs an explicit decision, not a silent OnceCell. Smaller change with most of the payoff: replace the peer_changed bool with a three-way kind on LanDialError (local identity, unreachable, peer changed), log the build and connect errors in probe_picker_windows, map the local-identity kind to its own picker and overlay copy, and wrap the picker handshake in the existing remote_connection::await_approval (both callers are in the bin crate). Then fix or delete the 'built once' doc line. The SCRIBE_REMOTE_PEER hardening is a separate feature: NoServerPins is documented design (lan_dial.rs:95-100). Existing lan_dial/tests.rs and remote_connection/tests.rs keep passing; new copy needs remote/tests.rs additions under the existing @lat anchors.

## remote-conn-scoped-state-4: Connection-lifetime remote state lives in window-lifetime stores and is reset piecemeal, differently for local and remote redials

- **Lane:** maintainability (2 owned-state split / 3 flags meaningful in one state)
- **Reviewer verdict:** Partially confirmed; value 2/5; effort M; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 3/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/remote_chrome.rs:63-78 (RemoteChrome fields)`
- `crates/scribe-client/src/remote_chrome.rs:116-144 (displace, reclaim, sever)`
- `crates/scribe-client/src/lan.rs:78-96,173-200 (LanChrome dial and route)`
- `crates/scribe-client/src/remote_connection.rs:85-98 (Recovery::retire)`
- `crates/scribe-client/src/remote_connection.rs:155-157 (RemoteChrome::new() on redial)`
- `crates/scribe-client/src/main.rs:17762-17811 (local supervise loop, no reset)`
- `crates/scribe-client/src/main.rs:18045-18052,18110,18129-18130 (per-connection resets in serve_connection)`
- `crates/scribe-client/src/main.rs:21204-21271 (on_welcome)`
- `crates/scribe-client/src/main.rs:7434-7443 (reclaim_window)`

**Evidence**

RemoteChrome mixes three lifetimes in one Mutex: machine-level tailnet chrome (peers, env), a window-level automation queue (actions), and per-connection link state (displaced, severed). This dial's status and route sit in LanChrome beside the owning-side approval prompt. 'What belongs to one connection' is reset in six places: serve_connection (four capability atomics plus session controls, 18048-18052), the tear request (18110), the post-select cleanup (18129-18130), on_welcome, Recovery::retire (clipboard and agent prompt, remote only) and attempt (RemoteChrome replaced wholesale, remote only). The wholesale replace also drops queued correlated actions, although queue_correlated_action's doc says they 'must survive until execution or an explicit failure report'. LanChrome.dial is never reset on a redial: begin_dial sets only route (lan.rs:174-176), and a TCP-level failure returns before settle_dial, so transport_label() keeps reporting the previous Accepted. On the local path nothing clears displaced except a user reclaim; an exhaustive grep finds one reclaim() caller and one RemoteChrome::new() outside construction.

**Why it matters**

Adding any per-connection fact means choosing one of three stores and remembering which of six reset sites applies to which transport. Plausible stale state, not reproduced: a local window displaced by a remote controller keeps its lost-control banner (and frozen input, main.rs:13592/13634) across a server handoff redial even if the new Welcome assigns it the window, because the local loop never clears displaced. Whether the server re-assigns ownership there was not verified.

**What the auditor ruled out**

lat.md/client.md:1135 documents RemoteChrome as 'the one piece of state the reader and view share' and says the dial lives in LanChrome, so the placement is intentional but the lifetime mix is not discussed. lat.md 4359 says reclaim is the only way back from displaced; I found no statement about displaced surviving a reconnect. Checked on_welcome and the local supervise loop for any reset (none). The dropped correlated actions are probably harmless because the stream that would carry the failure report is gone.

**Proposed change**

Split by lifetime without widening privacy. 1) In remote_connection.rs add struct LinkState { dial: LanDialStatus, route: Option<PeerTransport>, displaced: Option<LostControlState>, severed: Option<LanRefusal> } stored as Shared.link: Arc<Mutex<LinkState>>. 2) RemoteChrome keeps peers, env and actions; LanChrome keeps approval, peers and env. 3) Add one fn begin_connection(shared, transport) called from serve_connection for both transports that resets LinkState and the capability atomics, replacing the scattered resets; Recovery::retire keeps the consent-specific part. 4) Decide explicitly whether a local redial keeps displaced, and encode it there.

**Pinned by**

Existing remote_chrome/tests.rs and lan/tests.rs (displace/reclaim/sever and dial status move with the fields), remote_connection/tests.rs a_dropped_stream_rejoins..., and main.rs test of redial_for_reclaim (22328-22339). New: a test that a redial after a TCP failure reports no transport label.

**Enables / depends on**

Best done after remote-link-outcome-1, which removes supervise's read of RemoteChrome.severed.

**Reviewer: what was re-checked**

Re-read remote_chrome.rs:63-144, lan.rs:78-200, remote_connection.rs:85-98,155-157, main.rs:7434-7443, 17762-17811, 18045-18052, 18110, 18129-18130, 21126-21157, 21204-21271. The facts hold. RemoteChrome carries peers and env, the automation queue, and per-link displaced and severed. The only RemoteChrome::new() outside construction is remote_connection.rs:156, and the only reclaim() caller is main.rs:7435. The wholesale replace on a remote redial drops queued correlated actions, against the doc at remote_chrome.rs:148-150. begin_dial sets only route (lan.rs:174-176), and a build or TCP failure in dial_remote returns before settle_dial (main.rs:17916-17926), so transport_label() keeps the previous Accepted. Neither on_welcome nor the local supervise loop clears displaced. What does not hold is the framing. The 'six reset sites' are not six copies of one decision: they sit at different lifecycle points for stated reasons (capabilities before Hello at 18045-18047, the tear request after Hello at 18104-18110, create-origin invalidation after the select at 18127-18130). The remote-only retire is documented policy (lat.md/client.md:4329, 'A retired stream loses its clipboard jobs, consent prompts and capability state'). The placement of dial state in LanChrome and link state in RemoteChrome is documented at lat.md/client.md:1135. The one behavioural consequence offered (a stale lost-control banner after a local handoff redial) was not verified against the server by the auditor or by me. Not in specs/017, specs/022 or .beads.

**Reviewer: corrections**

'Reset in six places' overcounts a shared decision; three of the six are stream-lifecycle steps that cannot move to a single begin point. The stale transport label is visible only while the full-window Recovery overlay is up, and arguably correct (the window is still a Tailscale window). The dropped correlated actions on a remote redial lose their completion report along with the stream, as the auditor already noted.

**Reviewer: assessment of the proposal**

The single begin_connection reset does not work as written. dial_remote calls settle_dial(Accepted) before serve_connection runs (main.rs:17939-17943), so resetting LinkState.dial at connection start would erase the Accepted that transport_label() needs (main.rs:14507) and the status bar would lose its route label. Dial-phase state has to reset at begin_dial; link-phase state at Hello; they are two moments, not one. Moving the displaced reset from before the dial (remote_connection.rs:155-157) to serve_connection also changes when the banner disappears on a remote redial. Splitting the structs moves @lat-anchored tests (remote_chrome/tests.rs:34,47; lan/tests.rs:105,133) from the lib into the bin and rewrites lat.md/client.md:1135. Smaller change with most of the payoff: (1) make begin_dial reset dial to Idle; (2) replace the wholesale RemoteChrome::new() with a retire_link() method that clears displaced and severed and leaves the queue, peers and env; (3) decide in one line whether a local Welcome clears displaced, after checking server behaviour across a handoff, and pin it with a test. That is roughly half a day and does not add a third shared store. Do it after remote-link-outcome-1, which removes supervise's read of severed.

## remote-dead-api-5: Test-only public methods in the remote/LAN lib modules are invisible to dead-code lints and to the module-level reachability ratchet

- **Lane:** maintainability (9 dead weight / 8 tests pinning unused surface)
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 2/5, confidence 5/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/remote.rs:378-389 (RemoteConnect::on_severed)`
- `crates/scribe-client/src/remote.rs:771-777,815-841 (ReconnectOverlay::set_attempt, is_settled, click_action)`
- `crates/scribe-client/src/lan.rs:138-142,155-160,167-171,196-200 (approval_pending, online_peer_count, env, dial)`
- `crates/scribe-client/src/remote_chrome.rs:98-103,110-114 (online_peer_count, env)`
- `crates/scribe-client/src/lan_dial.rs:139-143 (LanDialer::target)`
- `crates/scribe-client/src/lan_dial.rs:336-343 (From<IdentityError> for LanDialError)`
- `crates/scribe-client/src/lib.rs:85-137 (pub mod list)`

**Evidence**

Exhaustive grep over crates/scribe-client/src. Zero callers anywhere: RemoteConnect::on_severed, LanDialer::target, From<IdentityError> (build uses map_err). Callers only in tests: ReconnectOverlay::set_attempt, click_action and is_settled; LanChrome::dial, approval_pending and online_peer_count; RemoteChrome::online_peer_count. LanChrome::env and RemoteChrome::env have no production reader. on_severed duplicates the 'Remote access was turned off on {peer}' string that settled_refused owns (remote.rs:384 and 808). The recovery overlay's click path synthesises PickerKey::Enter/Escape (main.rs:15777-15783) instead of calling click_action, and supervise builds a new overlay per attempt instead of calling set_attempt.

**Why it matters**

These modules are pub mod in lib.rs and consumed by the bin, so rustc cannot flag unused pub items, and tools/check-reachability.sh tracks modules, ServerMessage variants and LayoutActions, not methods. Unused winit-era API therefore accumulates and its tests make it look load-bearing; a reader changing reconnect behaviour finds two click models and two attempt-update models.

**What the auditor ruled out**

Read tools/check-reachability.sh's header and its ServerMessage section: no symbol-level tracking. Checked main.rs for each name. Comments mention the winit client port as the origin of several of these. Not listed in specs/017.

**Proposed change**

Delete the items above together with their tests (remote/tests.rs, lan/tests.rs, remote_chrome/tests.rs entries), or demote the test-only accessors to #[cfg(test)]. Keep refusal_lines as the single owner of the 'turned off' copy. No ratchet impact: nothing moves out of main.rs.

**Pinned by**

The tests that exercise these methods are removed with them; production behaviour is pinned by the remaining remote/tests.rs picker tests and remote_connection/tests.rs.

**Enables / depends on**

Shrinks the surface touched by remote-link-outcome-1 and remote-status-sink-2.

**Reviewer: what was re-checked**

Grepped every name across crates/ and apps/ and read each definition. Zero callers anywhere: RemoteConnect::on_severed (remote.rs:378-389), LanDialer::target (lan_dial.rs:139-143), From<IdentityError> for LanDialError (lan_dial.rs:339-343; build uses map_err at 126-127), LanChrome::env (lan.rs:167-171) and RemoteChrome::env (remote_chrome.rs:110-114). Test-only callers: ReconnectOverlay::set_attempt and click_action (remote/tests.rs:251-259), is_settled (used by click_action and remote/tests.rs:256), LanChrome::dial (lan/tests.rs:110-118), approval_pending (lan/tests.rs:42-68), online_peer_count on both chromes (lan/tests.rs:100, remote_chrome/tests.rs:29). on_severed duplicates the 'Remote access was turned off on {peer}' copy at remote.rs:384 and 808. The live overlay click path synthesises PickerKey::Enter / Escape (main.rs:15777-15783) and supervise builds a fresh overlay per attempt (remote_connection.rs:146-150), so click_action and set_attempt are a second, unused model. tools/check-reachability.sh tracks lib modules, ServerMessage variants and LayoutActions only (header lines 13-16, body 180-262), so none of this is ratcheted. Not in specs/017 or .beads; no lat.md wiki link targets any of these symbols.

**Reviewer: corrections**

LanChrome::env and RemoteChrome::env belong in the zero-caller group: no test calls them either. 'Delete with their tests' is wrong for the test-only accessors. Those asserts sit inside tests that pin live behaviour and carry @lat anchors: remote/tests.rs:246-260 also covers key_action; lan/tests.rs:35-68 covers park, dismiss and take; lan/tests.rs:81-128 and remote_chrome/tests.rs:17-32 cover set_peers and the dial state behind transport_label. The tests must be trimmed, not removed, and lat.md/test.md kept in step.

**Reviewer: assessment of the proposal**

Works, in two tiers. Tier 1 (no test or lat changes): delete on_severed, LanDialer::target, the From<IdentityError> impl, and both env() accessors. After removing the From impl, the `self` in `use scribe_server::lan::identity::{self, DeviceIdentity}` (lan_dial.rs:40) becomes unused and must be dropped; the compiler catches it under -D warnings. The env fields stay because status_line still reads them. Tier 2: delete set_attempt and click_action and trim their asserts; for dial, approval_pending, online_peer_count and is_settled prefer leaving them or rewriting the asserts against live observables over adding #[cfg(test)] items to lib modules, since non-module #[cfg(test)] is itself a tracked drag signal. If remote-status-sink-2 lands, LanDialStatus::AwaitingApproval and dial() should be settled there, not here. Nothing moves out of main.rs, so neither ratchet is affected. The safely_automatable flag applies to tier 1; tier 2 also needs lat check.

## Examined and found sound

- RemoteConnect picker (remote.rs:154-185): a real Stage enum; set_windows checks host and port and stale probes are cancelled by dropping the Task (main.rs:4966-4994), so late results cannot land on the wrong stage.
- Recovery prompt (remote_connection.rs:49-112): Mutex<Option<Prompt>> plus oneshot; respond() takes the sender once, so a double click cannot cancel the next dial; the select in attempt() disables the branch when the prompt is cleared.
- LinkWatch::probe (remote_connection.rs:300-314): notify_one stores a permit so there is no lost wakeup; the watch is per connection so a stale reply cannot rescue a new stream (tested); a remote window sends ListWindows only from the probe (poll_window_list returns early for remote), so permits stay 1:1.
- ProgressReader plus 'never cancel a partial frame' (remote_connection.rs:256-289): a watchdog timeout retires the whole stream instead of restarting a framed read, matching the docs/solutions entry and lat.md 4339.
- await_approval (remote_connection.rs:36-47): handshake is pinned and reused across the select, so the pending branch does not restart the read.
- lan_dial vs remote_dial as modules: no longer two dial implementations. remote_dial.rs is the env contract, reopen records and the shared transient_local_request; lan_dial.rs is the only TLS dial. The duplication is in the two callers (finding 3).
- Recovery overlay backdrop clicks (remote_picker.rs:84-110): dismiss_on_backdrop=false for recovery, so a click meant for the terminal cannot close the window; matches lat.md.
- Debian postinst env regex vs is_remote_window_env (dist/debian/postinst:773-786, remote_dial.rs:119-121,168-176): the Rust side re-filters every record through reopen_env, so the shell pattern is not a second source of truth; both use the runtime dir.
- Remote takeover flag: attempt() sets takeover only on the first attempt and reopen_env strips SCRIBE_REMOTE_TAKEOVER, so auto-reconnect and update-reopen never displace a controller.
- notification_dispatcher (mod.rs, linux.rs): one named thread with a current-thread runtime, drains its channel on D-Bus failure; untouched since April.
- IPC thread model (main.rs:17702-17717): one std thread with a current-thread tokio runtime per window; no blocking calls found on it in the remote path apart from load_config in the probes (covered in finding 2).
- LanRefusal copy tables (lan.rs:240-248, remote.rs:965-983): two exhaustive matches, so a new refusal variant fails to compile rather than drifting silently.

## Not covered

Not read in depth: share.rs and share/tests.rs (outline only), mirror_window.rs (outline only, 1409 lines, no fix commits), mirror_size.rs, lan_approval.rs, lost_control.rs, x11_focus.rs (25 cfg attributes, last fix 2026-09-17), native_window.rs, update.rs, notifications.rs, notification_dispatcher/tests.rs. The 'platform cfg sprawl' lens was only counted, not audited: x11_focus.rs is the one concentrated site and is stable. Server-side behaviour was read only where needed (resolve_window_claim, handle_transient_get_lan_dial_identity); I did not verify how the server treats a displaced local connection across a handoff, whether ListLanPeers/ListRemotePeers at connect acts as a subscription, or which update paths leave the local server cold at relaunch. No code was run, so the failure paths in findings 1, 3 and 4 are from code reading only. The roughly 29 remote_target.is_some() and 11 is_remote branches in main.rs were counted but not audited individually.
