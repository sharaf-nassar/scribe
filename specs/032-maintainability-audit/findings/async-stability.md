# Audit findings: async-stability

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Server = one multi-thread tokio runtime; `run_server_loop` (main.rs:397) is the block_on future and its top-level `select!` (main.rs:553) polls the local accept loop, the handoff listener, Ctrl+C and SIGTERM on the main thread. All other work is detached `tokio::spawn`: one task per connection (`handle_client`) plus a per-connection output drain task (`OutputSink`, bounded and drop-and-resync), one PTY reader task per session (`pty_reader_task`), a pidfd child-exit watcher per session, and singleton loops (updater, GitHub CI tracker, CI sweeper, state dump, env-status/agent forwarders, remote supervisor, mDNS browse).

Shared state: `LiveSessionRegistry`, `WindowShares`, `WorkspaceManager` (tokio RwLocks), `TransferGate` (tokio Mutex, outermost), `SharedCiViews`. Per session: `Term` and image seam (tokio Mutex, images before term), `pty_write` (tokio Mutex over the PTY WriteHalf), `input_handoff`, `SessionExitGate` (cancel + exit CAS + reader JoinHandle), `AttachedSinks` (std Mutex).

Output is queue + drain task with explicit overflow policy. Input (PTY writes) has no owner: every caller locks `pty_write` and awaits `write_all` under its own policy. Handoff (handoff.rs) is hand-rolled synchronous nix socket I/O called from the async listener; the crash-recovery dump reuses its serializer every 30 s. Only 5 production `select!` in ipc_server.rs (rest are tests); production unbounded channels are 6, not 17.

pty, remote-core, cli and hook-helper are small and mostly synchronous or terminal-select only.

## handoff-readers-not-quiesced: Handoff snapshot assumes PTY reads are paused, but nothing pauses them: output read after the snapshot is lost to the successor

- **Lane:** stability (concurrency-lifecycle / invariant in comments)
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Severity 4/5, Likelihood 4/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/ipc_server.rs:15221-15292 (serialize_live_for_handoff; Term lock taken and dropped per session at 15244-15248; comment 'Reads are already paused' at 15265)`
- `crates/scribe-server/src/handoff.rs:434-470 (process_handoff_peer: only latches workspace transfers before the snapshot)`
- `crates/scribe-server/src/handoff.rs:726-754 (serialize_state)`
- `crates/scribe-server/src/main.rs:588-598 ('The readers are deliberately left running')`
- `crates/scribe-server/src/ipc_server.rs:15393-15404 (defuse_for_handoff: 'These readers die with the process')`
- `crates/scribe-server/src/ipc_server.rs:12649-12664, 12753-12760 (pty_reader_task loop; only cancel, read and clipboard arms)`
- `lat.md/terminal-images.md:1002, 1008-1009, 1041-1048`

**Evidence**

lat.md states 'A zero-downtime upgrade pauses PTY reads mid-stream' and 'the handoff runs on the shutdown path with every reader parked on a read() that will never answer'; the code comment at ipc_server.rs:15265 repeats it. No such pause exists. grep for pause/quiesce in ipc_server.rs, handoff.rs, session_exit.rs and state_dump.rs finds only that comment; `PtyReaderState` has a `cancel` waiter and no pause; `begin_handoff` (workspace_transfer.rs:167) only refuses workspace transfers. Sessions are snapshotted one at a time while every reader task keeps running on the worker threads. The old process then keeps reading the shared master fds through: the remaining sessions' snapshots (10-40 ms each for `snapshot_term` alone per specs/017 baselines.md:272-276, plus ANSI+zstd), msgpack encode, the blocking send, the receiver's decode and socket takeover, the ACK, and defuse. Claim introduced with afe906c7 / 1176e0be (image state across handoff).

**Why it matters**

Bytes the old reader consumes after its session's snapshot go into the old Term and to still-connected clients, but never reach the successor's Term, which is rebuilt from the snapshot. When clients redial, the successor replays its Term (RIS + state), so that output disappears from scrollback. If the lost span contained a mode change (alt-screen, bracketed paste, mouse reporting) or split an escape/APC sequence, the pane stays wrong until the application redraws. The image seam's 'paused framing' export is likewise taken from a framer that is still advancing. Every upgrade with a pane producing output during the window (AI agents streaming is the product's core case) hits this.

**What the auditor ruled out**

Searched for any pause, gate, epoch or reader stop on the handoff path (none). Checked whether cancel is used (main.rs:593-597 says explicitly not, because it would drive the exit funnel). Checked that the successor does not start reading before the old process releases server.lock (handoff.rs:908-912), so the dual-reader window is tiny; the single-reader loss window is the problem. Checked lat.md/server.md Handoff section (895-960): no mention of an accepted loss window. Not in specs/017 dispositions; not in .beads/interactions.jsonl.

**Proposed change**

Add `PtyReadGate` (new small type beside `SessionExitGate` in session_exit.rs): a `watch::Sender<bool>` paused flag plus a parked-reader counter. (1) `select_pty_read_or_clipboard` gets a biased first arm on `gate.pause_requested()`; at loop top in `pty_reader_task` a paused reader acks and awaits `gate.resumed()` or `cancel`. A reader mid-chunk finishes the chunk, then parks. (2) `process_handoff_peer` calls `gate.pause_and_wait(READER_JOIN_TIMEOUT)` next to `begin_handoff()`, before `prepare_handoff_payload`. (3) The failure path in `wait_for_successful_handoff` calls `gate.resume()` next to `abort_handoff()`. The periodic state dump does not pause. Then the lat.md sentences become true instead of aspirational.

**Pinned by**

New characterization test in handoff_tests.rs, e.g. `handoff_snapshot_quiesces_readers`: a session with a writer feeding the slave continuously; after the pause is acknowledged and `serialize_live_for_handoff` returns, bytes written afterwards must still be readable from a dup of the master fd, and `term_commit` must not advance. Existing handoff_tests.rs round-trip tests pin the payload.

**Enables / depends on**

Makes the image-seam handoff export sound. Pairs with handoff-blocking-io.

**Reviewer: what was re-checked**

Re-read the whole path. crates/scribe-server/src/ipc_server.rs:15242-15274 snapshots sessions one at a time (Term lock taken at 15244, dropped at 15248) and the comment at 15265 asserts 'Reads are already paused'. Nothing pauses them: pty_reader_task (12649-12664) and select_pty_read_or_clipboard (12724-12762) have only cancel / read / clipboard / sync-timeout arms; SessionExitGate (session_exit.rs:92-113) has cancel and reader_done only; process_handoff_peer (handoff.rs:434-470) only calls begin_handoff() (448) before prepare_handoff_payload. A grep for pause/quiesce across ipc_server.rs, handoff.rs, session_exit.rs, state_dump.rs, workspace_transfer.rs finds only that comment and doc text in terminal_image_handoff.rs:1-11. main.rs:593-598 and ipc_server.rs:15387-15392 say explicitly that readers are left running and die with the process. The successor cannot read until after the ACK and server.lock (handoff.rs:906-912), so bytes the old reader consumes between a session's snapshot and old-process teardown reach the old Term and still-attached clients but never the successor's Term. lat.md/terminal-images.md:1000, 1008-1009, 1041, 1047-1048 state the pause as fact. Not in specs/017 dispositions and no matching entry in .beads/interactions.jsonl (beads scribe-aq1.14/.24 closed the image handoff work without mentioning a pause). Strongest evidence the auditor missed: specs/020-terminal-images/plan.md:123 planned it explicitly ('Upgrade pauses PTY reads, waits for a bounded active decode to commit or cancel ... The child stages the scene before resuming reads'), so this is a designed step that was never built, not a deliberate trade-off.

**Reviewer: corrections**

(1) The text-loss window predates the image commits; afe906c7/1176e0be only introduced the false 'already paused' claim, they did not introduce the loss. (2) The window does not end at defuse: readers keep running until runtime.shutdown_timeout (main.rs:146) tears the workers down, after the server-lock guard is dropped when the run function returns, so there is also a small theoretical dual-reader overlap. (3) The same false comment executes on the 30 s dump path, since state_dump.rs:115 reuses serialize_state; there the reader is live by design, so the Term snapshot and the seam export are not mutually atomic for dumps either. (4) terminal_image_handoff.rs:3 repeats the claim and needs the same doc fix. (5) Sessions created by already-connected clients after the snapshot are also absent from the payload; only workspace transfers are latched (handoff.rs:448). Not part of this finding but the same root cause.

**Reviewer: assessment of the proposal**

The shape is right: stopping the reader from consuming the fd needs a signal in the read select; holding the Term lock is not enough because a reader blocked on term.lock() has already consumed its chunk. Hidden couplings to handle: (a) the sync-timeout arm (ipc_server.rs:12732-12744) also mutates the Term and seam, so the gate must precede both select variants; (b) a reader parked in an inline await (the PTY reply writes at 12938, 13245, 13754-13767, 14176, 14349) cannot acknowledge, so pause_and_wait must time out and then proceed as today; (c) resume must run on every failure return of process_handoff_peer (four early returns at 441, 454, 460, 465) next to abort_handoff at handoff.rs:374. A missed resume freezes every pane on a server that keeps serving after a version-mismatch handoff, which is a real production path; (d) the dump path must not pause. A single process-wide watch flag plus a parked counter is smaller than a per-session gate. Whatever is built, correct the comment at 15265 and the lat.md sentences in the same change. Verification needs a live or e2e handoff under continuous output (tests/e2e func/hot-reload.sh style); unit tests alone cannot prove it.

## pty-write-no-owner: PTY writes are awaited inline with four different policies; local input and reader replies have no bound or cancellation, so one non-reading child freezes a whole window's input

- **Lane:** stability (concurrency-lifecycle / head-of-line blocking)
- **Reviewer verdict:** Confirmed; value 4/5; effort L; regression risk medium
- **Auditor scores:** Severity 4/5, Likelihood 3/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/ipc_server.rs:9760-9786 (write_legacy_input: write_all under input_handoff + pty_write, no timeout, exit gate unused)`
- crates/scribe-server/src/ipc_server.rs:6391-6415 (run_client_message_loop: only `is_remote` input goes to lanes; local dispatch is awaited inline, and `dispatch.await` is completed even after the exit arm fires)
- `crates/scribe-server/src/ipc_server.rs:9852-9876 (handle_focus_changed)`
- `crates/scribe-server/src/ipc_server.rs:13751-13768, 12938, 13245-13246, 14176, 14349 (reader task awaiting write_term_response / write_clipboard_reply inline, outside the cancel select)`
- `crates/scribe-server/src/ipc_server.rs:14537-14546 (write_term_response)`
- `crates/scribe-server/src/ipc_server.rs:14117-14125 (spawn_empty_pty_reply: one detached task per denied OSC 52 read)`
- `crates/scribe-server/src/ipc_server/remote_input.rs:103-128, 172-216 (per-session lanes racing exit.cancelled, remote only)`
- `crates/scribe-server/src/ipc_server/mobile_control.rs:271-294 (same write under timeout(INPUT_DEADLINE = 2 s))`

**Evidence**

One resource (`pty_write: Arc<Mutex<WriteHalf<AsyncPtyFd>>>`) has four write policies: remote desktop = per-session lanes cancelled by the exit gate (added two days ago in 872925f5 'fix: keep remote desktops responsive under backpressure', documented in lat.md/server.md 'Remote input scheduling' and docs/solutions/.../remote-window-stalls-under-backpressure.md); mobile = 2 s timeout; local desktop = inline unbounded `write_all` on the connection task; PTY reader replies = inline unbounded on the reader task (7 sites), or an unbounded detached spawn. A Linux PTY accepts roughly 4 KiB (n_tty) plus an 8 KiB flip buffer before the master write would block; pastes up to 4 MiB are admitted (protocol.rs:72).

**Why it matters**

Paste more than about 12 KiB of multi-line text into a local pane whose foreground process is not reading stdin (a build, `sleep`, a busy AI CLI). `write_all` pends, so `dispatch_message` never returns and that window's single connection stops processing every later frame: keys to other panes, CloseSession, Resize, even Ctrl+C for the stuck pane. If the client disconnects, the loop still awaits the dispatch (6412-6413), so the connection task, its client-slot permit and its window claim stay held until the child reads or dies. Separately, the reader blocks on `pty_write.lock()` behind that paste the first time the application emits a DA/DSR/OSC colour query. It then stops draining output, the child blocks on write and never returns to read stdin: a permanent per-session deadlock. The reader is not in its `select!` at that point, so the exit gate's cancel is not observed; close falls back to the 2 s detach.

**What the auditor ruled out**

Read lat.md/server.md:2030-2034: the lanes are described for remote only and nothing states local inline writes are intentional. specs/017 #21 and #58/59 covered the output direction (stalled client socket) only, not PTY input. Checked that the paste path yields the lock between 4 KiB chunks (9771-9777); that helps only if the current chunk can complete. Checked the canonical-mode overflow-drop case: it applies only when the buffered input has no newline. Not tracked in .beads.

**Proposed change**

Give the write half one owner. Step 1 (small): route local Key/Paste/Focus through the existing `remote_input::Pending` lanes by removing the `is_remote` guards at ipc_server.rs:6358, 6391 and 6407 (rename the module `input_lanes`); the lanes already race `exit.cancelled()` and enforce the 1024-job / 8 MiB caps. Step 2: add a per-session bounded `PtyReplyQueue` (mpsc of small byte vectors) drained by one task that owns reply writes and selects on the exit gate; replace the 7 inline `write_term_response(..).await` / `write_clipboard_reply` sites and `spawn_empty_pty_reply` with `try_send`, discarding with a warn on overflow. Step 3: mobile_control uses the same queue or lane.

**Pinned by**

Existing crates/scribe-server/src/ipc_server/tests/remote_pty.rs fixtures (hold one pane's writer, exercise another pane, ordered paste completion, disconnect) re-run with a local `ConnState`. New test: reader keeps draining output while `pty_write` is held and a DA query arrives.

**Enables / depends on**

Removes the last unbounded await from the reader task, so a reader can always observe cancel and the proposed handoff pause gate.

**Reviewer: what was re-checked**

Re-read each policy. Local path: run_client_message_loop routes only `is_remote && remote_input::is_input(&msg)` to lanes (ipc_server.rs:6391); everything else is dispatched inline, and after an exit arm fires the loop still runs `dispatch.await` (6412-6413). write_legacy_input (9760-9786) holds input_handoff and pty_write and awaits write_all per 4 KiB chunk with no timeout and no race on handles.exit, although the exit gate is already in LegacyInputHandles (9724). handle_focus_changed (9852-9876) is the same shape. AsyncPtyFd is O_NONBLOCK (crates/scribe-pty/src/async_fd.rs:58-63), so a full PTY input queue pends the future instead of erroring. Reader-side inline writes are exactly the seven sites cited (12938, 13245-13246, 13754, 13762, 13767, 14176, 14349), all via write_term_response (14537-14546), which locks pty_write and write_alls outside the cancel select; spawn_empty_pty_reply (14117-14125) is a detached unbounded task. Remote lanes race exit.cancelled (ipc_server/remote_input.rs:113-118) and cap at 1024 jobs / 8 MiB (20-21, 105). Mobile uses timeout(INPUT_DEADLINE = 2 s) (mobile_control.rs:13, 294, 403). MAX_ATOMIC_PASTE_BYTES is 4 MiB (protocol.rs:72). lat.md/server.md 'Remote input scheduling' (2030-2034) and docs/solutions/runtime-errors/remote-window-stalls-under-backpressure.md describe the lanes as a remote fix and say nothing about local being intentionally inline. specs/017 #20/#21 cover the output direction only. Nothing in .beads.

**Reviewer: corrections**

The head-of-line block on the local connection holds as described. The 'permanent per-session deadlock' is narrower than stated: it needs a foreground program that emits a terminal query and then never reads stdin while still producing enough output to fill the PTY; most programs that send DA/DSR/OSC queries read stdin for the reply, which drains the paste. It is a plausible corner, not the common outcome. 'A busy AI CLI' is a weak example because event-loop TUIs keep reading stdin; realistic triggers are synchronous foreground jobs (builds, sleep, hung ssh) in cooked mode with a multi-line paste. The kernel buffer sizes quoted (4 KiB n_tty plus 8 KiB pty flip buffer) are from memory of Linux internals and were not verified in this repo.

**Reviewer: assessment of the proposal**

Direction is right, but step 1 is not a three-guard deletion. The lane semantics were designed for remote peers: a PTY write error ends the connection ('remote PTY input uncertain; disconnecting', remote_input.rs:137-140), disconnect cancels unstarted jobs, and overflow closes the stream with an error (ipc_server.rs:6396-6399). Applied to local windows that changes behaviour for (a) a client that types then exits, (b) crates/scribe-test/src/daemon.rs and the e2e scripts that send KeyInput and may disconnect, (c) a child that dies mid-write, which would drop the whole local window connection instead of logging a warn (9781-9783). Input also becomes unordered relative to non-input frames (Resize, CloseSession) for local windows. Step 2's 'discard with warn on overflow' can hang programs waiting for a DA or OSC reply, and the queue must be one FIFO per session to keep the ordering documented at 12933-12934 (image replies precede Term metadata replies). Smaller first step with most of the safety payoff: race the per-chunk write in write_legacy_input and write_term_response against the exit gate, and bound reader replies with a timeout, so a close always unwinds; that does not fix head-of-line blocking, which genuinely needs the lanes. Pin with the remote_pty.rs fixtures re-run under a local ConnState, as proposed.

## handoff-blocking-io: Handoff sender does blocking, unbounded, unchecked socket I/O on the main task that also runs the accept loop and signal handling

- **Lane:** stability (blocking on async / swallowed short write)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 5/5, Likelihood 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- crates/scribe-server/src/handoff.rs:757-771 (send_state_bytes: `sendmsg` byte count discarded at 766-768)
- `crates/scribe-server/src/handoff.rs:434-470 (process_handoff_peer: sync recvmsg/sendmsg/read_ack between awaits)`
- `crates/scribe-server/src/handoff.rs:791-811 (read_ack: blocking recvmsg, no timeout)`
- `crates/scribe-server/src/handoff.rs:378-432 (listener never set O_NONBLOCK; peer from rustix accept is blocking)`
- `crates/scribe-server/src/handoff.rs:968-994 (receiver read_exact_bytes: waits forever for missing bytes)`
- `crates/scribe-server/src/main.rs:131-140, 553-586 (handoff listener is an arm of the block_on future's select with start_ipc_server, ctrl_c and SIGTERM)`

**Evidence**

`socket::sendmsg` returns the number of bytes sent; the state write (length prefix plus up to 256 MiB) ignores it. The peer socket is blocking, and the call runs on the process's main thread because `run_handoff_listener` is polled inside `runtime.block_on`. A SIGCHLD handler is installed process-wide by alacritty_terminal (tty/unix.rs:283, signal-hook `register(SIGCHLD)`) once any fresh session has been spawned; SIGINT and SIGTERM handlers come from tokio. Process-directed signals are delivered preferentially to the main thread. A blocking AF_UNIX stream send interrupted after partial progress returns the partial count rather than restarting.

**Why it matters**

(a) Short write: a child exit (shell, git, gh, bd helper) while the main thread is blocked mid-send truncates the state. The sender proceeds to send the fds and block in `read_ack`. The receiver's `read_exact_bytes` swallows the 3-byte 'fds' marker as state (its SCM_RIGHTS are discarded because that recvmsg passes no cmsg buffer) and blocks waiting for bytes that never come. Both sides hang. The postinst watchdog then times out and takes the cold-restart fallback (lat.md/architecture.md:418), which ends every session; in the deferred auto-update mode the old server recovers only once the receiver is killed. (b) No bound: any receiver stall between connect and ACK pins the main thread in recvmsg, so the old server stops accepting local connections and stops handling SIGTERM/Ctrl+C. A service stop then needs SIGKILL and skips the final state dump.

**What the auditor ruled out**

Confirmed the accept path uses `rustix::net::accept` with no flags and that `register_owned` (scribe-pty/src/async_fd.rs:27-34) does not set O_NONBLOCK. Confirmed tokio::process uses pidfd on Linux, so the SIGCHLD handler comes from alacritty's Pty, not tokio. Receiver-side MSG_WAITALL short reads fail safe (error, old server loops back). lat.md/server.md 'Socket Takeover' discusses the bind/ACK window but nothing about timeouts or short writes. Not in specs/017; not in .beads. The window is milliseconds per megabyte, so (a) is rare per upgrade, but it recurs every release and the consequence is total session loss.

**Proposed change**

Minimal: in `send_state_bytes` loop until all bytes are written (mirror `read_exact_bytes`, retry on EINTR), and set SO_RCVTIMEO/SO_SNDTIMEO on the accepted peer fd (about 10 s) so `read_upgrade_request`, the send and `read_ack` are bounded; a timeout returns false and the server keeps serving. Better: move the synchronous exchange into `tokio::task::spawn_blocking` inside `process_handoff_peer` (payload and peer fd moved in) so the accept loop and signal arms stay live while a handoff is in flight.

**Pinned by**

handoff_tests.rs round-trip tests. Add a unit test for `send_state_bytes` over a socketpair with a small SO_SNDBUF and a slow reader (asserts the full length arrives), and one for `read_ack` timing out against a silent peer.

**Enables / depends on**

Prerequisite for bounding the handoff pause in handoff-readers-not-quiesced.

**Reviewer: what was re-checked**

Code claims hold line by line. send_state_bytes (handoff.rs:757-771) issues one sendmsg over [len, state] and discards the returned count (766-768). accept_handoff_peer (416-432) uses rustix::net::accept with no flags, and neither the listener (384, cloexec only) nor register_owned (scribe-pty/src/async_fd.rs:27-34) sets O_NONBLOCK, so the peer is blocking. read_upgrade_request (696-718) and read_ack (791-811) are single blocking recvmsg calls with no timeout; no SO_RCVTIMEO/SO_SNDTIMEO anywhere in handoff.rs. process_handoff_peer (434-470) runs these synchronously between awaits, and run_handoff_listener is an inline arm of the select at main.rs:553-586 inside runtime.block_on (main.rs:131), alongside start_ipc_server, ctrl_c and SIGTERM, so the main thread is pinned for the whole exchange. On the receiver, read_exact_bytes (968-994) loops on plain recvmsg with no cmsg buffer and would absorb the 3-byte 'fds' marker (782) as state after a short send, then block. alacritty_terminal 0.26.0-rc1 src/tty/unix.rs:283 does register a SIGCHLD pipe handler. Not in specs/017, not in .beads; lat.md/server.md 'Socket Takeover' covers the bind/ACK window only.

**Reviewer: corrections**

The trigger likelihood for (a) is overstated on Linux. SIGCHLD from a child's exit is directed first at the thread that forked it, and PTY children are forked inline on a tokio worker (session_manager.rs:541 -> 381-382), not on the main thread; only kill-style signals (SIGTERM/SIGINT) prefer the main thread. That is my reading of kernel behaviour, not something verified in this repo. macOS delivery is less targeted, so (a) is more plausible there. Likelihood on Linux is closer to 1 than 2. The 'deferred auto-update: old server recovers only once the receiver is killed' statement is consistent with the code (EOF on read_ack returns false and loops at 366-375) but depends on an external watchdog I did not trace end to end. The main-thread block during a normal handoff is intentional-by-construction and brief; the defect is that it is unbounded and that the short write is unchecked.

**Reviewer: assessment of the proposal**

Split it. (1) Looping send_state_bytes until all bytes are written, retrying EINTR, is behaviour-preserving, small, and testable with a socketpair and a small SO_SNDBUF: do this. (2) Timeouts are not behaviour-preserving and carry a hazard the auditor did not mention: the receiver renames its listener over the live socket path before sending the ACK (handoff.rs:903-906). If the sender's read_ack times out after that rename, the old server returns false and keeps running with the lock, while the receiver has ACKed, believes it succeeded, and blocks in acquire_server_lock (912) owning the socket path. New dials then queue on a server that never accepts. Any timeout must be generous and should apply to read_upgrade_request and the state send, not naively to the ACK wait. (3) spawn_blocking for the exchange keeps the accept loop and signal arms live during a handoff, which widens the window in which new connections mutate state the payload no longer carries (only transfers are latched at 448); treat that as a design change, not a refactor.

## state-dump-inline-snapshot: 30 s crash-recovery dump re-snapshots and re-compresses every session inline on an async worker, under each Term lock and the transfer gate

- **Lane:** stability (blocking on async / guard held across heavy work)
- **Reviewer verdict:** Already tracked / by design; value 2/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 5/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/state_dump.rs:105-150 (dump_now: serialize_state, then rmp encode inline)`
- `crates/scribe-server/src/state_dump.rs:166-197 (spawn_dump_task, dirty-gated on one global generation)`
- `crates/scribe-server/src/handoff.rs:726-754 (serialize_state holds workspace_transfers.lock() across the whole capture, line 737)`
- `crates/scribe-server/src/ipc_server.rs:15242-15260 (per session: term.lock, snapshot_term, drop, build_session_replay on the async task)`
- `crates/scribe-server/src/session_manager.rs:1264-1310 (snapshot_term copies visible grid plus full scrollback)`
- `crates/scribe-server/src/attach_flow.rs:378-402 (the same snapshot + build_session_replay, done in spawn_blocking with an owned guard)`
- `crates/scribe-server/src/ipc_server.rs:4961 (Hello with ci_run_bar waits on the same transfer gate)`

**Evidence**

specs/017 #18 moved the attach path's snapshot+zstd off the async task; the crash-recovery dump added later (031a4c45, 2026-08-23) reuses `serialize_live_for_handoff`, which still does both inline. specs/017 baselines.md:272-276 measures `snapshot_term` at 10.3 ms / 27.6 MiB (120x36) and 40.5 ms / 46 MiB (200x50) per session at the default 10,000-line scrollback, before ANSI encode and zstd. `mark_dirty` is one process-wide counter bumped by every PTY feed, so one spinner in one tab makes the dump rebuild all N sessions every 30 s. With 20 tabs that is roughly 0.2-0.8 s of snapshot time plus encoding and about 0.5-1 GiB of allocation churn per tick, on one worker thread.

**Why it matters**

Each tick blocks a tokio worker for the whole walk. Each session's reader stalls for its snapshot (Term lock). The transfer gate is held throughout, so workspace transfers and any connecting client's `Hello` (4961) wait for the dump. Cost scales with session count times scrollback, not with what changed, so the server gets steadily worse for the users who keep the most tabs open.

**What the auditor ruled out**

Read lat.md/server.md 'Crash Recovery Dump' (1026-1036): it documents dirty-gating by one generation and that sealing/writing is in spawn_blocking (state_dump.rs:143-149), but says nothing about collection cost. No per-session cache or commit comparison exists in serialize_live_for_handoff. lat.md/server.md:211 explains the registry guard is released before the Term locks, which is correct and unrelated. Not in .beads.

**Proposed change**

Extract the spawn_blocking(snapshot_term + build_session_replay) block from attach_flow.rs:378-402 into one function (e.g. `build_replay_blocking(term: Arc<Mutex<Term>>) -> io::Result<(SessionReplay, u64)>`) and call it from `serialize_live_for_handoff`. Add a per-session `ReplayCache { key: (term_commit, cols, rows), replay: SessionReplay }` on `LiveSession`; the dump reuses the cached replay when the key is unchanged (resize must change the key). Do the final `rmp_serde::to_vec_named` inside the existing spawn_blocking at state_dump.rs:143. The handoff path gets the same cache for free, which also shortens the handoff window.

**Pinned by**

lat.md tests 'Dump round-trips through the sealed envelope' and handoff_tests.rs. Add a test that two consecutive dumps with no intervening output perform zero `build_session_replay` calls (counter on the cache).

**Enables / depends on**

Shrinks the loss window in handoff-readers-not-quiesced and the pause it would need.

**Reviewer: what was re-checked**

The measured facts hold: dump_now (state_dump.rs:106-165) awaits handoff::serialize_state and then rmp_serde::to_vec_named (130) inline; serialize_state holds workspace_transfers.lock() across the capture (handoff.rs:737); serialize_live_for_handoff does snapshot_term under the Term lock and build_session_replay on the async task (ipc_server.rs:15244-15260); attach_flow.rs:378-403 does the same pair inside spawn_blocking with an owned guard; Hello with ci_run_bar takes the same gate (ipc_server.rs:4961); baselines.md:272-276 gives 10.33 ms / 27.6 MiB and 40.52 ms / 46.0 MiB per snapshot. But the central complaint, that every dirty tick rebuilds all sessions regardless of what changed, is documented as a deliberate ceiling with the exact proposed remedy named as the deferred upgrade path: state_dump.rs:49-57 ('Every tick that finds new activity re-snapshots and re-encodes every live session ... ponytail: full-state dump per dirty interval; switch to per-session dirty tracking with cached replays if profiling ever shows the 30 s tick mattering') and lat.md/server.md:1066 ('which is the deliberate ceiling: per-session dirty tracking with cached replays is the upgrade path'). `ponytail:` is this repo's convention for accepted shortcuts with a named upgrade (specs/022-debt-paydown/spec.md:5). Holding the transfer gate across the capture is also deliberate (handoff.rs:732-736, spec 029 C4). The auditor supplied extrapolated arithmetic, not a profile, so the documented condition for doing the work has not been shown to be met.

**Reviewer: corrections**

The auditor's refutation note that lat.md 'says nothing about collection cost' is wrong: lat.md/server.md has two 'Crash Recovery Dump' sections (1026 and 1056) and the second one (1062-1066) states the full-state cost and the deferral; the site comment at state_dump.rs:51-57 says the same. No ponytail-debt bead for it was found in .beads/interactions.jsonl, so it is documented by design rather than ledger-tracked. The undocumented residue is narrower than the finding: the snapshot plus zstd and the final msgpack encode run on an async worker instead of the blocking pool, which contradicts the comment's 'keeps that work off any hot path' and the precedent set by specs/017 #18 for the attach path (spec.md:114). The 0.2-0.8 s per tick figure assumes 20 sessions each with a full 10,000-line scrollback.

**Reviewer: assessment of the proposal**

Do only the residual slice: extract the spawn_blocking(snapshot_term + build_session_replay) block from attach_flow.rs:383-403 into a shared helper, call it from serialize_live_for_handoff, and move rmp_serde::to_vec_named into the existing spawn_blocking at state_dump.rs:145. That is behaviour-preserving and small. The ReplayCache keyed on (term_commit, cols, rows) is the deferred design and is riskier than rated: the Term is mutated outside the reader's commit counter (the legacy-snapshot drain at attach_flow.rs:384-397, history-cap changes via update_history), so a stale cached replay is possible, and the proposal would feed that same cache into the live handoff, where a stale replay is worse than a slow one. It should wait for the profiling evidence the code comment asks for.

## detached-task-failure-unobserved: No supervision for long-lived tasks: a panicking PTY reader leaves a registered session nobody drains or finalizes

- **Lane:** stability (concurrency-lifecycle / detached tasks (structural))
- **Reviewer verdict:** Partially confirmed; value 2/5; effort S; regression risk medium
- **Auditor scores:** Severity 3/5, Likelihood 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/ipc_server.rs:9498 (reader JoinHandle parked in the exit gate)`
- `crates/scribe-server/src/ipc_server.rs:12649-12664 (pty_reader_task: finalize only on normal loop exit)`
- `crates/scribe-server/src/ipc_server.rs:13431-13456 (finalize_pty_reader: the only place mark_reader_done and the exit funnel run for the reader)`
- `crates/scribe-server/src/session_exit.rs:155-195 (handle awaited only by a close: ReaderJoin::Failed is just logged)`
- `crates/scribe-server/src/main.rs:438, 462, 533; crates/scribe-server/src/ipc_server.rs:11168, 15426, 15506, 15545; crates/scribe-server/src/updater.rs:188; crates/scribe-server/src/github_ci.rs:1538 (singleton loops spawned with the handle dropped)`

**Evidence**

Production spawns in scope: about 35 with the JoinHandle dropped. Only four are retained and observed (reader handle in the gate, output drain task, state-dump task, attach fan-out). The release profile keeps unwind (Cargo.toml:236-239 sets no panic strategy), so a panic kills one task and the server continues. The reader task runs alacritty_terminal's Term/grid, vte, the graphics framer and the image seam on untrusted program output; workspace lints deny panics in first-party code only.

**Why it matters**

If `process_pty_chunk` panics, `finalize_pty_reader` never runs: `mark_reader_done` is not sent, the exit CAS is unclaimed, and the session stays in `live_sessions` with a dead reader. The master fd is no longer drained, the child blocks on write, the pane is frozen, and no `SessionExited` is published; the only trace is the default panic message. The same shape applies to the singleton forwarders: a panic silently ends CI updates, env-status forwarding, agent activity or update checks until the next server process.

**What the auditor ruled out**

Looked for catch_unwind, a panic hook, JoinSet or any task awaiting these handles (none; `panic = "deny"` in Cargo.toml:193 is the clippy lint). The child-exit watcher still fires when the child eventually dies, so the session is cleaned up at that point, but a child blocked on a full PTY does not die. Shutdown itself is fine without a supervisor: the process exits and `runtime.shutdown_timeout` bounds stragglers. I found no recorded reader panic in docs/solutions or git log, so likelihood is rated low.

**Proposed change**

Smallest fix: a `ReaderExitGuard` held in `PtyReaderState` whose Drop, when not disarmed by `finalize_pty_reader`, calls `exit_gate.mark_reader_done()` and spawns `finalize_session_exit(.., ChildExit::UNKNOWN)` with an error log, so a panicked reader takes the normal exit funnel. For the singletons: a `spawn_supervised(name, fut)` helper in main.rs that awaits the JoinHandle in a tiny task and logs `error!` with the task name on panic; use it at the 9 singleton sites. No restart logic.

**Pinned by**

New test: a reader whose chunk handler panics (test-only injected fault at the PtyReaderState level) results in `SessionExited` and removal from the registry. Existing session-exit tests in ipc_server/tests cover the funnel.

**Reviewer: what was re-checked**

The reader mechanism reads as claimed. start of the task is `exit_gate.set_reader(tokio::spawn(pty_reader_task(state)))` (ipc_server.rs:9498); pty_reader_task calls finalize_pty_reader only after the loop returns normally (12652-12663), and finalize_pty_reader (13431-13456) is the only reader-side caller of mark_reader_done and the exit funnel. The JoinHandle is awaited only by join_reader_by (session_exit.rs:175-195), where a panic becomes ReaderJoin::Failed and is just logged by the close path (ipc_server.rs:9900). There is no catch_unwind, panic hook or JoinSet in crates/scribe-server/src, and the release profile sets no panic strategy (Cargo.toml [profile.release]: opt-level, lto, strip only), so a panic unwinds one task. The nine singleton sites are real spawns with dropped handles (main.rs:438, 462, 533; ipc_server.rs:11168, 15426, 15506, 15545; updater.rs:188; github_ci.rs:1538). However the finding is speculative on its own evidence: no recorded reader panic exists, first-party panics are lint-denied (Cargo.toml:190-196), and the title overstates the end state.

**Reviewer: corrections**

'Nobody finalizes' is too strong: a user close still works (cancel, join returns Failed, the close proceeds), and the child-exit watcher finalizes when the child dies; the real effect is a silently frozen pane until one of those happens. The panic is not untraced: the default hook prints message and location to stderr, which the service journal captures. The '~35 dropped / only four observed' counts were not re-derived; the rubric's measured total is 48 tokio::spawn in the server including tests. The singleton half is close to an anti-finding: a log-only spawn_supervised at nine sites adds a task name to an already-printed panic and nothing else.

**Reviewer: assessment of the proposal**

The Drop-based ReaderExitGuard has a hazard the auditor did not address. Drop also runs when the task is dropped without panicking, and that is exactly what happens to every reader on the handoff exit path: readers are deliberately left running (main.rs:593-598) and are dropped at runtime.shutdown_timeout (main.rs:146). A guard that fires there would either call tokio::spawn during runtime teardown or drive finalize_session_exit for sessions just handed to the successor, the precise outcome session_exit.rs:48-51 and ipc_server.rs:15387-15392 forbid. It would have to gate on std::thread::panicking(), and no unit test of the funnel covers that path. A safer equivalent: wrap the loop inside pty_reader_task in futures_util's catch_unwind (AssertUnwindSafe) and route a new ReaderStop::Panicked through finalize_pty_reader, bypassing the watcher deferral at 13436 since the child is still alive. That keeps ownership of PtyReaderState, needs no Drop logic, and cannot fire on task drop. Note the behavioural consequence either way: the funnel drops the PtyGuard and hangs up the user's child process; that trade against a frozen pane should be an explicit decision. Drop the nine-site supervisor.

## updater-install-blocks-worker: Update install runs pkexec/dpkg (Linux) or hdiutil plus a 30 s sleep-poll (macOS) synchronously on a tokio worker

- **Lane:** stability (blocking on async)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 3/5, confidence 5/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/updater.rs:381-413 (async try_install: sync verify_signature at 402 and install_update at 410)`
- crates/scribe-server/src/updater.rs:686-730 (Linux install_update: `Command::new("pkexec")...status()` at 703-704)
- `crates/scribe-server/src/updater.rs:732-760 (macOS install_update: swap_bundle_from_dmg)`
- `crates/scribe-server/src/updater.rs:877-893 (wait_for_handoff: std::thread::sleep(500 ms) loop up to HOT_RELOAD_HANDOFF_TIMEOUT = 30 s)`
- crates/scribe-server/src/updater.rs:899-917 (restart_server_in_place: blocking `.output()`)
- `crates/scribe-server/src/updater.rs:610-622 (verify_signature reads the whole asset synchronously)`

**Evidence**

`run_updater_select_loop` is a spawned async task (updater.rs:188); `install_update` is a plain fn called without spawn_blocking (the file has no spawn_blocking at all, while tailnet.rs:391 wraps its `lsof` call). `pkexec dpkg -i` blocks for the polkit authentication dialog (user-paced, potentially minutes) and then the whole package install including postinst.

**Why it matters**

One runtime worker is parked for the entire install. On a machine with one or two cores that is all or half of the server's capacity: PTY readers, output drains and IPC dispatch stall while the password dialog is open. On larger machines it is a capacity loss plus the usual hazard that tasks woken by the last `broadcast(Installing)` just before the block may be queued on the parked worker. Every in-app update takes this path.

**What the auditor ruled out**

main.rs:142-146 and lat.md/server.md:213 show the shutdown side was already designed for blocking-pool stragglers (5 s `shutdown_timeout`), which is consistent with these calls belonging on the blocking pool. The handoff itself still proceeds because it runs on the main thread, so this is not a deadlock. Not in specs/017 (the updater was out of that audit's scope); not in .beads.

**Proposed change**

In `try_install`, wrap both `verify_signature(&asset_path, &sig_path)` and `install_update(&verified_asset)` in `tokio::task::spawn_blocking` (move the `VerifiedAsset`, which owns the fd, into the closure) and map JoinError to `ScribeError::UpdateInstallFailed`. No other change.

**Pinned by**

Existing updater and macos_install unit tests (the install functions are unchanged). Manual check under the dev identity that `UpdateProgress` still arrives in order.

**Reviewer: what was re-checked**

spawn_updater does `tokio::spawn(run_updater_loop(...))` (updater.rs:188) and try_install (382-413) calls the plain synchronous verify_signature (402) and install_update (410) directly. Linux install_update (686-730) runs `std::process::Command::new("pkexec").args(["dpkg", "-i", ...]).status()` (703-704), which blocks for the polkit dialog plus the whole package install and postinst. macOS install_update (732 onward) does the bundle swap and reaches wait_for_handoff (877-893), a std::thread::sleep(500 ms) poll up to HOT_RELOAD_HANDOFF_TIMEOUT, and restart_server_in_place uses a blocking `.output()` (910 onward). verify_signature (610-622) reads the staged asset synchronously. grep finds no spawn_blocking or block_in_place in updater.rs. The runtime is the default multi-thread builder (main.rs:126-129), so one worker is parked for the duration. broadcast (1054-1061) wakes window sink tasks immediately before the block, so a just-woken drain task can sit in the parked worker's non-stealable LIFO slot; that hazard is from tokio scheduler behaviour, not verified here. No disposition in specs/017 (no updater rows) and nothing in .beads.

**Reviewer: corrections**

The spawned function is run_updater_loop (188, defined at 195); run_updater_select_loop (237) is its inner loop. HOT_RELOAD_HANDOFF_TIMEOUT's 30 s value was not re-checked. One thing the fix does not change: after a successful hot reload the old server's exit already waits up to RUNTIME_SHUTDOWN_GRACE (5 s, main.rs:28, 146) for the thread parked in pkexec's wait, and that is true whether the thread is a worker or a blocking-pool thread.

**Reviewer: assessment of the proposal**

Works as proposed and is the smallest correct change. Both install_update variants share the signature `fn install_update(asset: &VerifiedAsset) -> Result<bool, ScribeError>`, so the edit lives entirely in platform-neutral try_install: move the paths into one spawn_blocking for verify_signature and move the VerifiedAsset (which owns the fd used for /proc/<pid>/fd/<n>, 702) into a second for install_update, mapping JoinError to UpdateInstallFailed. The fd stays open because the asset is owned by the closure for the call's duration. Send/'static bounds are checked by the compiler; the macOS branch compiles under the existing macOS CI job. Progress broadcasts stay ordered because they remain awaited in sequence around the two calls.

## Examined and found sound

- Connection read loop select (ipc_server.rs:6352, 4994): the framed read is raced only against arms that end the connection (sever, output failure, input-lane failure), so a cancelled partial frame is never resumed. Sound.
- Dispatch select (ipc_server.rs:6403): the dispatch future is pinned and awaited to completion after an exit arm fires, so a workspace transaction is never abandoned mid-commit. Sound, apart from the unbounded PTY write reported separately.
- PTY reader select (ipc_server.rs:12731, 12753): read, watch-backed cancel, sleep_until and mpsc recv are all cancel-safe; the closed-clipboard-channel hot loop from spec 017 #12 is fixed by parking (12777-12784).
- session_access::next_request (session_access.rs:318-338): the framed read is pinned and re-awaited after the expiry arm, preserving a partially read frame.
- github_ci tracker select (github_ci.rs:1690): cancelling poll_one mid-request only wastes the request (rate budget recorded, window retried); biased order is deliberate.
- Output path backpressure (ipc_server.rs:2461-2719, 2784-2846): bounded by bytes and frames, droppable PtyOutput shed with replay resync, stalled link closed, drain task joined with a timeout then aborted. Spec 017 #21/#58/#59 are closed.
- Lock order among shared registries: a scripted scan of every function binding two or more of live_sessions / window_shares / workspace_manager / workspace_transfers / ci_views found one consistent order (transfer gate, ci_views, live_sessions, window_shares, workspace_manager). The apparent inversions (handle_client_hello 5680/5714, clear_focused_issues_for_disconnect 6590/6602, apply_authoritative_grid 10337/10357, session_layout::windows 49/69) are block-scoped and never overlap.
- Per-session lock order: input_handoff, then pty_write, then term; image seam, then term. No path holds term while waiting for pty_write.
- Production unbounded channels are 6, not 17 (the rest are tests): session events are produced and drained by the same reader task per chunk; env_store ticks are zero-sized debounce pings; clipboard commands, CI detail commands, agent activity and prompt dismissals are client-paced with a dedicated consumer. None can grow without bound unless the reader itself is stalled (covered by pty-write-no-owner).
- interval() without MissedTickBehavior: only ipc_server.rs:11169 (30 s CI sweeper) and updater.rs:251 (>= 300 s). Burst catch-up is harmless at those periods; nit only.
- Pty::drop / waitpid (spec 017 #5/#6/#9): moved to spawn_blocking via PtyGuard, reader joins bounded at 2 s, runtime ends with shutdown_timeout(5 s). Closed.
- Per-viewport-report and per-resize timers (ipc_server.rs:10284, 10428): detached but self-terminating via deadline/generation checks (spec 017 #24/#25 closed).
- scribe-cli (main.rs:717) and scribe-hook-helper (main.rs:282) selects are terminal: whichever side finishes ends the process; hook sends are wrapped in a fixed emit budget.
- std::process::Command in shell_integration.rs and session_manager.rs 2093-2676 is test-only; tailnet lsof is already in spawn_blocking.

## Not covered

Not examined in depth: beads_board.rs (33 fs calls, one spawn_blocking, child-process timeouts), git_ref_watcher.rs, hook_ingress.rs, env_store keystore/store paths, lan/* and tailnet.rs beyond their spawn/interval sites, mirror_stream.rs, workspace transfer commit bodies (only their lock acquisition order), and scribe-remote-core client.rs (no production select; its async read/write paths were not traced). The std-Mutex guard inventory (85 Mutex sites) was sampled around AttachedSinks, input_authority and the output queue rather than read exhaustively. The Linux PTY buffer sizes and signal-interrupted send semantics cited in two findings come from kernel behaviour I know, not from a test run here (no cargo or runtime execution was allowed). macOS-specific behaviour of the handoff peer socket (flag inheritance on accept) was not verified.
