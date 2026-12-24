# Audit findings: server-lifecycle

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Server lifecycle, as audited (read-only; nothing executed).

- crates/scribe-server/src/main.rs: `run_normal_server` / `run_upgrade_receiver` / `run_launchd_managed` all end in `run_server_loop`. That is one future polled by `block_on` on the main thread, whose single `select!` holds the local IPC accept loop, the handoff listener, Ctrl+C and SIGTERM.
- handoff.rs: wire types `HandoffState` / `HandoffSession` / `HandoffWorkspace` (named msgpack, content-derived version 6/7/8), the sender (`run_handoff_listener`, raw blocking nix sockets) and the receiver (`receive_handoff`: read state, receive fds, bind-over the socket, ACK, flock).
- state_dump.rs reuses `serialize_state` and `HandoffState` as the at-rest crash-recovery format (sealed, dirty-gated 30 s).
- session_manager.rs: `SessionManager` is only a staging map plus the `MAX_SESSIONS` semaphore. `ManagedSession` owns the fds (AsyncPtyFd, `resize_fd` dup, pidfd, `PtyGuard`); `restore_from_handoff` rebuilds Terms from replays.
- ipc_server.rs (touched only for lifecycle): `LiveSession` registry, `stage_for_handoff` / `serialize_live_for_handoff`, `defuse_for_handoff`, `shutdown_pty_readers`, `pty_reader_task`.
- session_exit.rs: `SessionExitGate` (reader cancel, exit CAS, bounded join). pty_guard.rs: off-worker `Pty::drop`, SIGKILL watchdog, defuse. child_watch.rs: pidfd exit watcher. child_identity.rs: start-time token gating SIGHUP for inherited PIDs.
- workspace_manager.rs: workspaces, `session_to_workspace`, `session_to_window` and client-reported `window_trees`; validate-on-clone then commit; heal on restore.
- workspace_transfer.rs: `TransferGate` mutex, ledger and handoff latch.
- attach_flow.rs: lossless attach with bounded replay builds.

State ownership: per-session state lives in `LiveSession` behind an `RwLock` registry (lock order: transfer gate, live sessions, window shares, workspace manager). Handoff is the only path that moves fds between processes.

## server-lifecycle-handoff-listener-1: Handoff sender does blocking socket I/O inside the main select; a failed attempt parks the main thread in accept(2), and a listener error is treated as a completed handoff

- **Lane:** stability (concurrency-lifecycle (blocking calls on async, shutdown conflation))
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Severity 4/5, Likelihood 3/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/handoff.rs:378-414 (prepare_handoff_listener: blocking socket, no O_NONBLOCK, registered with AsyncFd)`
- `crates/scribe-server/src/handoff.rs:416-432 (accept_handoff_peer: readable().await then rustix::net::accept; clear_ready only on WouldBlock)`
- `crates/scribe-server/src/handoff.rs:358-376 (wait_for_successful_handoff retry loop)`
- `crates/scribe-server/src/handoff.rs:757-771 (send_state_bytes: sendmsg return value discarded)`
- `crates/scribe-server/src/handoff.rs:791-811 (read_ack: blocking recvmsg, no timeout)`
- `crates/scribe-server/src/main.rs:553-586 (select!: listener Ok and Err both yield handoff_triggered = true)`
- `crates/scribe-server/src/main.rs:588-599 (handoff exit path: defuse, no dump, no socket cleanup)`
- `crates/scribe-server/src/ipc_server.rs:2040-2078 (start_ipc_server accept loop runs inline in the same future)`
- `crates/scribe-pty/src/async_fd.rs:26-34 (register_owned does not set O_NONBLOCK)`

**Evidence**

Three defects share one cause: the handoff sender is raw blocking nix/rustix I/O polled inline by `run_server_loop`'s `select!`, which `block_on` runs on the main thread.

(a) Blocking accept after a failed attempt. The listen socket is created with only SOCK_CLOEXEC and `register_owned` does not set O_NONBLOCK, so it is a blocking fd inside an `AsyncFd`. The first accept works. After any failed attempt `wait_for_successful_handoff` loops; `readable().await` returns immediately because the cached readiness was never cleared (the tokio 1.54.1 docs for `AsyncFd::readable` say it keeps returning until an attempt fails with WouldBlock, which a blocking fd never does). `rustix::net::accept` then blocks the main thread until the next peer connects. While it is blocked, the IPC accept loop, Ctrl+C and SIGTERM arms are never polled.

(b) Listener error treated as success. main.rs:564-572 returns `true` for both `Ok` and `Err`. A bind, socket or accept error (for example EMFILE) therefore takes the handoff exit path: every Pty is defused, there is no final dump and no socket cleanup, and the process exits 0. The unit has `Restart=on-failure` and the plist has `KeepAlive.SuccessfulExit=false`, so nothing restarts it. The initial commit (111aeec4) simply shut down on Err; the `handoff_triggered` bool added later merged the two cases.

(c) Unbounded blocking I/O. `sendmsg` of a multi-megabyte state and `read_ack` have no timeout. The `sendmsg` byte count is ignored; a short write (signal-hook's SIGCHLD handler targets the main thread) would desynchronise the stream and leave both sides in `recvmsg` forever. The accepted peer fd is not CLOEXEC (rustix-1.1.6 `accept` is plain accept(2)).

Receipts: the accept pattern dates from the initial commit and the retry loop was wrapped around it in 528a932a. handoff.rs has 19 commits and 9 fix commits; main.rs has 42 and 13. Commit 536890e0 and the `HANDOFF_VERSION` doc both describe a "stuck old server" after a failed handoff and added a client-side force-kill fallback, which is consistent with (a) but I did not prove the link.

**Why it matters**

Trigger for (a): any failed attempt. Examples are a version refusal (a designed path: lat.md says the old server "keeps serving until a compatible upgrade succeeds"), a receiver decode failure, or any same-UID process that connects to handoff.sock and fails peer verification.

Result: existing connections keep working on worker threads, but new local connections (new windows, CLI, hook-helper events) queue in the backlog unanswered. SIGTERM is swallowed because the tokio handler is installed but its future is never polled, so `systemctl stop` runs to its timeout and SIGKILL, and the final state dump is skipped. This lasts until another `--upgrade` peer connects.

Trigger for (b): an accept or bind error on the handoff socket. Every session is lost and the server exits 0.

**What the auditor ruled out**

- Read the tokio 1.54.1 `AsyncFd::readable` docs and the rustix 1.1.6 accept backends (no flags).
- Confirmed nothing sets O_NONBLOCK on the listen fd: grep for nonblock in handoff.rs and handoff_tests.rs is empty; the only `set_nonblocking` is `AsyncPtyFd::new`.
- Confirmed `start_ipc_server` is awaited inline and not spawned.
- lat.md/server.md (Handoff: Protocol, Socket Takeover) documents the retry loop and says the old server keeps serving; it does not mention blocking.
- handoff_tests.rs has no test of `run_handoff_listener`; tests/e2e/func/hot-reload.sh covers only the success path.
- Not in specs/017 and not in .beads/interactions.jsonl.
- Not executed. The short-write part of (c) is a low-probability path; (a) and (b) follow directly from the code.

**Proposed change**

1. handoff.rs: bind with `tokio::net::UnixListener::bind(path)` after `prepare_handoff_socket`; `accept_handoff_peer` becomes `listener.accept().await`. Delete the hand-rolled readiness loop and the `register_owned` use.
2. Convert the accepted stream with `into_std()`, `set_nonblocking(false)` and read/write timeouts (`HANDOFF_IO_TIMEOUT`, about 30 s to match the Debian watchdog). Run `receive_upgrade_request`, `send_handoff_payload` and `receive_handoff_ack` in one `spawn_blocking`; the payload is still built async beforehand. Make `send_state_bytes` loop until every byte is written.
3. main.rs: replace the bool with `enum LoopExit { HandoffCompleted, Shutdown }`. Wrap the listener arm in `handoff::supervise_handoff_listener` that logs an `Err` and re-binds with backoff, so only `Ok(())` can select the defuse path.

The wire protocol is unchanged.

**Pinned by**

No existing test covers the sender loop. Add e2e tests/e2e/func/handoff-refused-keeps-serving.sh: connect a non-server process to handoff.sock (peer verification fails), then assert that a new `scribe-test daemon start` connects and that SIGTERM stops the server within the grace period. tests/e2e/func/hot-reload.sh keeps pinning the success path.

**Enables / depends on**

Makes the F4 EMFILE case non-fatal. Gives the sender a place to hang the reader quiesce and resume of finding 2.

**Reviewer: what was re-checked**

Re-read the whole sender path; all three parts hold.

(a) Blocking accept after a failed attempt. handoff.rs:384 creates the listen socket with `cloexec_flag()` only (SOCK_CLOEXEC, handoff.rs:1047-1056), and `register_owned` (scribe-pty/src/async_fd.rs:26-33) registers without setting O_NONBLOCK; only `AsyncPtyFd::new` calls `set_nonblocking` (async_fd.rs:58). `accept_handoff_peer` (handoff.rs:416-432) clears readiness only on WouldBlock, which a blocking fd never returns. After `process_handoff_peer` returns false, the loop at handoff.rs:366-375 re-enters; `readable()` resolves from cached readiness and `rustix::net::accept` (plain accept(2), rustix-1.1.6 linux_raw/net/syscalls.rs:133-137) parks the thread. That thread is the `runtime.block_on` thread (main.rs:126-131), which polls every arm of the `select!` at main.rs:553-586 inline. `start_ipc_server`'s accept loop is one of those arms and is not spawned (ipc_server.rs:2040-2078), so new local connections, Ctrl+C and SIGTERM all stop being polled. The WouldBlock arm shows the code was written expecting a non-blocking fd.

(b) Listener error treated as handoff. main.rs:564-572 yields `true` for both Ok and Err, so main.rs:589-598 defuses every Pty, skips `dump_now` and `cleanup_socket`, and returns Ok(()) (exit 0). dist/scribe-server.service has `Restart=on-failure`; the plist has `KeepAlive.SuccessfulExit=false`. The Err arm is reachable from any `prepare_handoff_listener` failure at startup (bind, chmod, register), not only from accept.

(c) Unbounded I/O. `send_state_bytes` (handoff.rs:757-771) discards the `sendmsg` byte count, and `read_ack` (791-811) and `read_upgrade_request` (696-718) are blocking `recvmsg` with no timeout. The receiver side does loop (`read_exact_bytes`, 968ff), so a short write on the sender deadlocks both ends. I did not prove the short write occurs in practice.

Intent and tracking: lat.md/server.md:904 documents "loops back to accept the next connection — it keeps serving", which (a) violates. Nothing in specs/017, specs/022 or .beads/interactions.jsonl covers it. tests/e2e/func/hot-reload.sh only exercises the success path.

**Reviewer: corrections**

Commit totals match (handoff.rs 19, main.rs 42 since July). Fix-commit counts by `fix` subject prefix are 6 and 11, not 9 and 13. Add to the triggers for (b): any startup failure in `prepare_handoff_listener`, which on the upgrade-receiver path happens after sessions were restored. The link to commit 536890e0's "stuck old server" remains unproven, as the auditor said.

**Reviewer: assessment of the proposal**

The direction is right, but step 2 as written adds a race the current code avoids by accident. Today the blocking exchange cannot be interleaved with the Ctrl+C or SIGTERM arms. If the exchange moves into `spawn_blocking` inside the select arm's future, SIGTERM can win after the payload and fds were sent. The old server would then run `dump_now` and `shutdown_pty_readers` and drop the PtyGuards (SIGHUP to children) while the detached blocking task completes the handoff and the successor takes ownership. Keep only the accept in the arm future, and run the exchange in the arm body or behind a committed flag the signal arms check.

Other points:
- `supervise_handoff_listener` with re-bind and backoff is more machinery than needed. On Err, logging and parking the arm (serve without hot upgrade) fixes the session-loss path.
- tokio's `UnixListener::bind` uses a larger backlog than the current 1. That is harmless because peers are still handled serially, which the fixed `.upgrade` staging name relies on (lat.md/server.md:926).

Smaller alternative (S) with most of the payoff:
- Add SOCK_NONBLOCK (or fcntl) on the listener so the existing WouldBlock/clear_ready loop works as written.
- Force the accepted peer back to blocking: macOS/BSD accepted sockets inherit O_NONBLOCK, Linux ones do not.
- Set SO_RCVTIMEO/SO_SNDTIMEO and call the existing `set_cloexec_if_needed` on the peer.
- Loop in `send_state_bytes` until every byte is written.
- Split Ok and Err in main.rs.

A unit test is feasible without Docker: a non-`--upgrade` test process connecting to the listener is exactly the failed-attempt path.

## server-lifecycle-handoff-quiesce-2: Handoff never pauses PTY readers, although code comments and lat.md say it does; output between snapshot and old-server exit is lost to the successor

- **Lane:** stability (invariant living in comments (handoff quiescence))
- **Reviewer verdict:** Confirmed; value 4/5; effort L; regression risk medium
- **Auditor scores:** Severity 3/5, Likelihood 4/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/ipc_server.rs:15221-15292 (serialize_live_for_handoff; comment at 15265 "Reads are already paused")`
- `crates/scribe-server/src/ipc_server.rs:12649-12762 (pty_reader_task / select_pty_read_or_clipboard: no pause arm)`
- `crates/scribe-server/src/main.rs:588-599 ("The readers are deliberately left running")`
- `crates/scribe-server/src/handoff.rs:444-456 (begin_handoff latches only the workspace TransferGate)`
- `crates/scribe-server/src/terminal_image_state.rs:2138-2146 (export_handoff doc: "Reads are already paused when this runs")`
- `lat.md/terminal-images.md:1001 ("A zero-downtime upgrade pauses PTY reads mid-stream")`
- `lat.md/terminal-images.md:1041 ("every reader parked on a read() that will never answer")`
- `crates/scribe-server/src/workspace_transfer.rs:165-180 (the only handoff latch)`

**Evidence**

`serialize_live_for_handoff` snapshots each Term in turn (snapshot, ANSI encode, zstd) while every `pty_reader_task` keeps running. The reader's select has arms for cancel, read, clipboard and sync-timeout only. A grep for pause/quiesc across scribe-server/src finds only the comments that assert a pause.

After the snapshot the old server sends the state, waits for the receiver to decode, bind and ACK, defuses, and only then lets the runtime shut down. main.rs:593 says the readers are left running on purpose (so no `SessionExited` is published), which contradicts ipc_server.rs:15265.

The successor does not read until it holds the flock, has rebuilt every Term and has activated readers. So every byte a child writes from its session's snapshot until the old runtime stops is consumed by the old process, forwarded to the clients that are about to disconnect, and never reaches the successor's Term.

The window is not small. Replays are built serially per session (attach_flow.rs:24-31 measures about 55 MiB transient per build at 10k scrollback), and lat.md says the Debian watchdog allows 30 s "for large handoff snapshots".

The image handoff work (afe906c7) exports the framer's partial control-string state on the premise that reads are paused. Without a pause that state is stale by the time the successor reads.

Only workspace transfers are latched. A `CreateSession`, tree report or title change after the snapshot is lost in the same way.

**Why it matters**

Trigger: an upgrade while any session is producing output, such as an AI agent streaming or a build running. This is the normal case for this product.

Result: the successor's Term for that session is missing a middle chunk. On reattach the client receives a RIS-prefixed replay of the stale state, so the display rewinds. The successor's parser then resumes mid-stream. Escape sequences that were split across the gap print as text. Relative-cursor redraws from TUIs corrupt scrollback. DEC mode changes made in the gap (alt-screen exit, mouse or paste modes, kitty keyboard flags) are lost until the app resets them.

A session created after the snapshot has its shell hung up when the old process exits, with no notice to the client.

**What the auditor ruled out**

- Searched for any mechanism (pause, quiesce, gate) in ipc_server.rs, handoff.rs, main.rs and session_exit.rs: none. `handoff_in_progress` is consulted only by the transfer and move handlers (ipc_server.rs:7894-8568).
- The Term mutex is held only for each snapshot, so it is not a pause.
- lat.md/server.md (Handoff: Defuse Strategy, State Transfer) does not claim quiescence. lat.md/terminal-images.md does, so documented intent and code disagree.
- tests/e2e/func/hot-reload.sh runs `wait-idle` before upgrading, so no test produces output during a handoff.
- Not in specs/017 or .beads.
- Not executed; the loss window is derived from control flow.

**Proposed change**

1. Add a reversible reader pause next to the existing cancel on `SessionExitGate` (session_exit.rs): `pause()`, `resume()`, a `PauseWaiter`, and a parked-ack watch.
2. In `select_pty_read_or_clipboard` add an arm for pause-requested. All existing arms are documented cancel-safe at ipc_server.rs:12721, so the new arm cannot drop a byte. On pause the reader acks, then awaits resume or cancel.
3. Add `handoff::quiesce_readers(live_sessions, READER_JOIN_TIMEOUT)`, called in `process_handoff_peer` right after `begin_handoff()` and before `prepare_handoff_payload`. Add `resume_readers` beside `abort_handoff()` in `wait_for_successful_handoff`.
4. `state_dump::dump_now` must not pause.
5. Refuse or hold `CreateSession` while the latch is set, reusing `handoff_in_progress`.
6. Fix the three comment and lat sites.

The kernel PTY buffer provides backpressure while readers are parked.

**Pinned by**

None today. Add e2e tests/e2e/func/hot-reload-under-output.sh: run a counter loop (`i=0; while :; do echo n$((i++)); sleep 0.001; done`) across `scribe-test server upgrade`, then assert the post-upgrade replay rows are a contiguous sequence. Add a unit test in handoff_tests.rs that a paused reader leaves bytes unread in the PTY and that resume delivers them.

**Enables / depends on**

Makes the terminal-image partial-framing export (spec 020) actually valid. Needs the failure and resume point that finding 1's sender restructuring clarifies.

**Reviewer: what was re-checked**

No pause exists. `select_pty_read_or_clipboard` (ipc_server.rs:12724-12762) has only cancel, read, clipboard and sync-timeout arms. `serialize_live_for_handoff` (15221-15292) takes each Term lock just for the snapshot (15244-15248) while the comment at 15265 says "Reads are already paused". The only handoff latch is `TransferGate::begin_handoff` (handoff.rs:448; workspace_transfer.rs:167-180), and it is read only by the transfer and move handlers (ipc_server.rs:7894-8527). main.rs:593-598 and `defuse_for_handoff`'s doc (ipc_server.rs:15385-15392) say the readers are deliberately left running. A grep for pause/quiesc in the server finds only comments.

The fds passed by SCM_RIGHTS share one open file description, so every byte the old reader consumes between its session's snapshot and process exit is gone for the successor. The successor does not start readers until it holds `server.lock`, which the old process releases only at exit (handoff.rs:908-912).

This is an unimplemented plan step, not just stale comments. specs/020-terminal-images/plan.md:123 and :219 specify "Upgrade pauses PTY reads ... stage before resume". The belief that it shipped also appears in:
- terminal_image_state.rs:2138-2146
- terminal_image_handoff.rs:1-14 (module doc)
- lat.md/terminal-images.md:1001, :1008-1009 ("quiescence is the pause") and :1041 ("every reader parked on a read() that will never answer")
- the closure note of bead scribe-8u0 ("reads paused, counters cannot drift")

Not tracked in specs/017, specs/022 or .beads. hot-reload.sh runs `wait-idle` before upgrading (line 12), so no test produces output across a handoff.

**Reviewer: corrections**

More sites assert the pause than the three listed: add terminal_image_handoff.rs:1-14, specs/020 plan.md:123 and :219, and lat.md/terminal-images.md:1008-1009.

Severity is narrower than stated for alt-screen TUIs. They redraw after the client's post-reattach resize (lat.md/server.md:970), so the lasting damage is to main-screen streaming output and inline (non-alt-screen) UIs.

A pause does not carry the text VTE parser's partial state. Only the graphics framer's prefix is exported, so an ordinary CSI split across the boundary still mis-parses. That gap exists today and would remain.

**Reviewer: assessment of the proposal**

Workable, and the natural shape given the arms are documented cancel-safe (ipc_server.rs:12721). Couplings the proposal leaves implicit:
- A reader can be inside `process_pty_chunk` (awaits Term and image-seam locks and client writes), so the parked-ack needs a bounded wait. On timeout it must degrade to today's behaviour and not stall the upgrade.
- Resume must be guaranteed on every failure exit. `process_handoff_peer` has four `return false` paths, and if finding 1 makes the exchange cancellable there is also a drop path. Use an RAII guard that resumes on Drop and is disarmed only on success; a missed resume freezes every terminal.
- On success the readers must stay parked and never enter the exit funnel. main.rs:593 forbids anything that publishes `SessionExited`.
- `state_dump::dump_now` shares `serialize_state`, so the pause must live in `process_handoff_peer`, not in the shared collector.
- Hook ingress and resize also mutate state after the snapshot. Pausing readers fixes byte loss only.

The lat.md and comment fixes are safe on their own and should land even if the pause is deferred; the scribe-8u0 test rationale currently rests on a false premise. This needs a Docker e2e under continuous output, so it cannot be validated by unit tests alone.

## server-lifecycle-resize-fd-cloexec-3: Every session's `resize_fd` is a non-CLOEXEC dup of the PTY master, so each later-spawned shell and helper inherits all earlier sessions' masters

- **Lane:** stability (fd ownership (CLOEXEC))
- **Reviewer verdict:** Confirmed; value 4/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 3/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/session_manager.rs:401 (into_managed_session: rustix::io::dup(&master_fd))`
- `crates/scribe-server/src/session_manager.rs:711-717 (restore_within_cap: rustix::io::dup(&owned_fd))`
- `crates/scribe-server/src/handoff.rs:422 (rustix::net::accept: peer fd not CLOEXEC)`
- `crates/scribe-server/src/ipc_server.rs:9938-9956 (signal_if_handoff_session: unproven identity falls back to "the reader's EOF path")`
- `crates/scribe-server/src/session_exit.rs:3-9 (doc lists the three master dups)`

**Evidence**

rustix-1.1.6 documents `io::dup` as "does not set the O_CLOEXEC flag ... use fcntl_dupfd_cloexec", and both backends call plain dup(2). Scribe uses it at exactly two sites, both creating the long-lived `resize_fd` (winsize updates and the fd sent by SCM_RIGHTS).

The other master copies are fine: rustix-openpty sets CLOEXEC, std `try_clone` uses F_DUPFD_CLOEXEC, and the vendored unix-ancillary sets CLOEXEC on received fds.

alacritty_terminal 0.26.0-rc1's `pre_exec` (tty/unix.rs:247-275) closes only its own master and slave, with no closefrom. So every child forked after session A exists inherits a read/write handle to A's PTY master. That covers every later tab's shell and its descendants, and the roughly 20 `Command::new` helper sites (git, updater, keystore). With N live sessions a new shell starts with N stray /dev/ptmx fds.

**Why it matters**

1. Kernel hangup on last master close no longer happens. Paths that rely on it leave shells running unlisted for as long as any later-spawned process lives. Those paths are: a server crash or SIGKILL (the unit uses `KillMode=process`); closing a handoff-inherited session whose identity check is not `Match` (documented fallback: "Those sessions still clean up through the reader's EOF path"); and the defuse-and-exit paths.
2. A closed session's pty pair stays allocated until every later-spawned process exits. macOS caps ptys at `kern.tty.ptmx_max`.
3. Any process in tab B can read (and so steal output from) or write tab A's terminal through the inherited fd.
4. Inherited fds count against each shell's own RLIMIT_NOFILE.

**What the auditor ruled out**

- Checked each master-fd origin for CLOEXEC: openpty yes, `try_clone` yes, SCM_RIGHTS receive yes (third_party/unix-ancillary/src/cmsg.rs:22, 90-114), `rustix::io::dup` no.
- Read alacritty's `pre_exec`: it does not close inherited fds.
- Grepped all crates for `io::dup(`: only these two sites.
- session_exit.rs and lat.md discuss the three dups only for EOF delivery, not inheritance.
- No test asserts fd flags. Not in specs/017 or .beads.
- Not executed. `ls -l /proc/<second-tab-shell>/fd` would confirm in seconds.

**Proposed change**

1. Replace both calls with `rustix::io::fcntl_dupfd_cloexec(&fd, 0)`.
2. Use `rustix::net::accept_with(listener, SocketFlags::CLOEXEC)` at handoff.rs:422 (moot if finding 1 moves the listener to tokio, which sets CLOEXEC).
3. Optionally add a small `fn dup_master_cloexec(fd) -> io::Result<OwnedFd>` in scribe-pty/src/async_fd.rs so there is one audited dup helper.

**Pinned by**

Add a unit test in session_manager.rs `tests_session_cap`: after `restore_within_cap` and after a real `create_session`, assert `rustix::io::fcntl_getfd(&session.resize_fd)` contains `FdFlags::CLOEXEC`. Optionally an e2e check that a second tab's `/proc/$$/fd` has no ptmx entries.

**Reviewer: what was re-checked**

session_manager.rs:401 and :712 are the only `rustix::io::dup` calls in the workspace (grep over crates/*/src). rustix-1.1.6 src/io/dup.rs:13-14 says the function "does not set the O_CLOEXEC flag ... use fcntl_dupfd_cloexec", and the linux_raw backend is bare `__NR_dup` (io/syscalls.rs:303-305). `resize_fd` lives for the whole session as `Arc<OwnedFd>` in `LiveSession` (ipc_server.rs start_session, 9269ff).

The server depends on registry alacritty_terminal 0.26.0-rc1 (Cargo.toml:50). Its `from_fd` pre_exec (tty/unix.rs:247-275) closes only that PTY's own `slave_fd` and `master_fd`, and std `Command` does not close other descriptors. So every later-spawned shell and every helper `Command::new` in the server inherits a read/write master for every earlier session.

The other master copies are CLOEXEC: std `try_clone`, and third_party/unix-ancillary/src/cmsg.rs:22 (MSG_CMSG_CLOEXEC) with the macOS fallback at cmsg.rs:90-101. handoff.rs:422 is plain accept(2), so the peer fd is not CLOEXEC either.

The consequence is real for paths that rely on kernel hangup at last master close. `signal_if_handoff_session` (ipc_server.rs:9938-9956) documents the unproven-identity fallback as cleanup "through the reader's EOF path"; server crash or SIGKILL under `KillMode=process` is the other. Nothing relies on inheritance: handoff passes fds by SCM_RIGHTS and the successor is spawned by postinst or launchd, not exec'd by the old server. Not in specs/017 or .beads.

**Reviewer: corrections**

The stranding is conditional. After a server crash the shells hang up in cascade, last-created first, as each exits and releases its inherited copies. It becomes permanent only when a later-spawned process survives SIGHUP (tmux server, ssh ControlMaster, agent daemons, nohup jobs), which is common in practice.

Step 2 of the proposal does not compile on macOS: rustix defines no `SocketFlags::CLOEXEC` on Apple targets, where `accept_with` discards flags and falls back to `accept` (rustix-1.1.6 backend/libc/net/syscalls.rs:346-361). A Linux-only test run would not catch that.

**Reviewer: assessment of the proposal**

Step 1 is correct and portable. `rustix::io::fcntl_dupfd_cloexec` and `fcntl_getfd` are in the `io` module (io/fcntl.rs:40, :105) and need no new feature flag. The fd keeps the same open file description, so winsize ioctls and SCM_RIGHTS passing are unaffected, and the receiver sets CLOEXEC on what it receives anyway.

For the peer fd, call the existing `set_cloexec_if_needed(&peer_fd)` helper (handoff.rs:1059) after accept; do not use `accept_with(.., SocketFlags::CLOEXEC)`.

Skip step 3. A helper for two call sites is not worth a new public function in scribe-pty.

The proposed unit test asserting `FdFlags::CLOEXEC` on `resize_fd` after `restore_within_cap` and `create_session` is sufficient. `safely_automatable` is true for step 1 plus the `set_cloexec_if_needed` variant only.

## server-lifecycle-handoff-wire-closure-4: The handoff and crash-dump wire is the transitive closure of about 15 volatile types with no golden bytes; the dump fully decodes HandoffState to use two fields

- **Lane:** maintainability (wire / persistence evolution)
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk low
- **Auditor scores:** Interest 4/5, Exposure 4/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/handoff.rs:69-148 (HANDOFF_VERSION history, handoff_state_version if-chain, handoff_version_accepted special case)`
- `crates/scribe-server/src/handoff.rs:178-310 (HandoffState / HandoffSession / HandoffWorkspace embed protocol, ai_state, github_ci, image and ledger types)`
- `crates/scribe-server/src/handoff_tests.rs:617-701 (PriorHandoffSession: hand-copied old shape re-encoded with today's nested types)`
- `crates/scribe-server/src/handoff_tests.rs:776-828 (positional compat test, also built from current types)`
- `crates/scribe-server/src/state_dump.rs:242-263 (decode_dump decodes full HandoffState; recovered_map_from_state uses env_envelope_id and session_replay only)`
- `crates/scribe-server/src/state_dump.rs:227-234 (a rejected dump is deleted)`
- `crates/scribe-server/src/workspace_transfer.rs:52-66 (untagged TransferLedgerEntry on the wire)`

**Evidence**

`HandoffState` reaches `SessionContext`, `ShellTool`, `SessionPromptState`, `WorkspaceTreeNode`, `PaneTreeNode`, `LayoutDirection`, the transfer and move result enums (scribe-common/src/protocol.rs: 62 commits), `AiProcessState` / `AiProvider` / `AiState`, `HandoffCiWindow` / `GithubRepository` / `CiRunState`, `SessionImageHandoff` and its replay and framing types, `TransferLedgerEntry`, `ScreenSnapshot` and `SessionReplay`.

rmp-serde 1.3 writes enum variants and struct keys by name. Renaming or removing a variant or field, or adding a required field, in any of these types breaks a forward hot upgrade with a decode error.

No test would catch that. The "prior version" tests serialize a hand-written `PriorHandoffSession` whose nested values are the current types, so old and new drift together. There are no `include_bytes!` or golden fixtures in handoff_tests.rs or state_dump.rs.

Versioning is derived from content by a hand-kept chain (Pi gives 8, images give 7, otherwise 6) plus a special case in `handoff_version_accepted`. The decision of whether silently dropping a new key is safe lives in a 40-line doc comment.

The dump has the same failure mode. Any incompatibility that forces a cold restart also makes `decode_dump` fail, because it decodes the workspaces, trees, CI windows and ledger that it then ignores. The file is deleted, so scrollback recovery is lost exactly when the cold restart needed it.

Receipts: 536890e0 (positional inserts silently broke N-1 reloads; sessions lost through force-kill), afe906c7 (v7), 459a4f00 (v8 for a new enum value), and the `WaitingForBackground` argument in lat.md/server.md:1012. handoff.rs has 9 fix commits in 19; handoff_tests.rs has 6 in 17.

**Why it matters**

Every future refactor of a nested protocol, AI-state, CI or image type is a silent hot-upgrade compatibility decision made far from handoff.rs, with green tests. The failure shows up only in the field: a refused handoff, then a user-approved cold restart that loses sessions, then a dump that is discarded as well.

**What the auditor ruled out**

- lat.md/server.md (Version Bumps) states the named-map rule and that renames must go through serde rename or alias. That is a convention. A grep finds one `serde(rename` and no alias in protocol.rs and ai_state.rs, and no test enforces it.
- lat.md (Crash Recovery Dump) documents the version gating as deliberate ("discarded, not misread"). That reasoning does not apply to a two-field view.
- Checked the direction: enum additions break only downgrade, which is refused safely before ACK. Renames, removals and new required fields break forward.
- specs/017 mandates additive handoff changes but has no fixture requirement. Not in .beads.

**Proposed change**

1. Golden fixtures. Add crates/scribe-server/src/handoff_fixtures/{v6_base,v7_images,v8_pi}.msgpack, written once by an `#[ignore]` generator from a fully populated state (every Option Some, every nested enum exercised). Add a test `released_handoff_payloads_still_decode_and_restore` using `include_bytes!`. Append one fixture per release and never regenerate.
2. Lenient dump view in state_dump.rs. Decode through a private `DumpView { version, sessions: Vec<DumpSessionView> }` with only `env_envelope_id` and `session_replay`; named maps ignore the rest. Recovery then depends on `SessionReplay` alone. Update lat.md "Dump rejects foreign versions".
3. Optional. Replace the if-chain with `const WIRE_GATES: &[(u32, fn(&HandoffSession) -> bool)]` and an accepted range, so the next non-droppable field is one table row.

**Pinned by**

Existing: `prior_version_payload_decodes_with_absent_child_identity`, `pi_provider_state_requires_v8_and_preserves_safe_handoff_directions`, and the state_dump tests behind the lat sections "Dump round-trips..." and "Dump rejects foreign versions" (the latter needs adjusting for step 2). New: the golden-fixture test.

**Enables / depends on**

Lets the ipc_server and protocol.rs refactors proposed by other audit lanes proceed without silently breaking hot upgrade.

**Reviewer: what was re-checked**

`HandoffState` and `HandoffSession` (handoff.rs:178-292) embed protocol.rs, ai_state, github_ci, image-handoff and ledger types directly, and the wire is `to_vec_named` (handoff.rs:493), so nested struct keys and enum variant names are part of the contract.

The compat tests do not pin old bytes. `PriorHandoffSession` (handoff_tests.rs:617-640) is a hand-copied field list whose nested values are today's `SessionContext`, `AiProcessState`, `AiProvider` and `SessionReplay`. `prior_version_payload_decodes_with_absent_child_identity` (672-701) and the positional test (776-828) encode from current types at test time. There is no `include_bytes!` or fixture in handoff_tests.rs, handoff.rs or state_dump.rs. A rename or removal in a nested type would change sender and receiver in the same test and stay green.

lat.md/server.md:1014 states the rule ("as long as renames go through serde rename/alias") as convention only. protocol.rs has `rename_all` attributes but no alias.

Dump: `decode_dump` (state_dump.rs:242-250) decodes the full `HandoffState`, while `recovered_map_from_state` (257-263) reads only `env_envelope_id` and `session_replay`. A decode failure deletes the file (227-233). The shared-fate argument holds: a format incompatibility that forces the cold restart is the same decode the new binary then runs on the dump the old server wrote on SIGTERM.

lat.md/server.md:1036 and :1044 document version gating of the dump as deliberate, but say nothing about why the unused workspace, CI and ledger fields must decode. Not tracked in specs/017, specs/022 or .beads.

**Reviewer: corrections**

`behavior_preserving: true` is wrong for step 2. A lenient view accepts dumps that are rejected and deleted today, and the proposal would edit the documented invariant "Dump rejects foreign versions".

Fix-commit counts by subject prefix are 6 of 19 for handoff.rs and 4 of 17 for handoff_tests.rs, not 9 and 6.

Fixtures named v6_base, v7_images and v8_pi generated from today's code pin today's encoding of those gates, not bytes from the historical releases. That is still the right regression baseline but should be labelled as such.

**Reviewer: assessment of the proposal**

Step 1 (golden bytes plus a decode-and-restore test) is the high-value part. It is additive and test-only, and it is exactly what makes a nested rename fail in CI. Generate the fixtures deterministically (fixed ids, every Option populated, every nested enum variant exercised) and add a short note that fixtures are appended and never regenerated. Step 1 alone would qualify as safely automatable.

Step 2 is sound in mechanism: serde ignores unknown map keys, so a `DumpView` of `version` plus `sessions[{env_envelope_id, session_replay}]` decodes any named-map payload. Keep the `handoff_version_accepted` gate on the view. Then the lat.md "rejects foreign versions" section and its test stay true, and only the nested-decode coupling is removed. It is still a behaviour change and needs a human decision.

Step 3 (`WIRE_GATES` table) is speculative generality for a three-branch chain that has changed twice; drop it.

## server-lifecycle-session-meta-spine-5: One new handed-off per-session field fans out to about nine hand-copied sites, including six full-literal test fixtures

- **Lane:** maintainability (change amplification / duplicated field mapping)
- **Reviewer verdict:** Partially confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/handoff.rs:202-292 (HandoffSession, 28 fields)`
- `crates/scribe-server/src/session_manager.rs:139-231 (ManagedSession mirrors the metadata)`
- `crates/scribe-server/src/session_manager.rs:251-297 (restored_managed_session: field-by-field copy)`
- `crates/scribe-server/src/session_manager.rs:412-443 (into_managed_session: same fields set to None)`
- `crates/scribe-server/src/ipc_server.rs:9269-9300 (start_session: destructure, then LiveSession literal)`
- `crates/scribe-server/src/ipc_server.rs:15175-15214 (stage_for_handoff: field-by-field copy back)`
- `crates/scribe-server/src/session_manager.rs:1467 (test fixture literal)`
- `crates/scribe-server/src/state_dump.rs:355-390 (test fixture literal)`
- `crates/scribe-server/src/handoff_tests.rs:73 (test fixture literal; a second at 153)`

**Evidence**

The clone report's "duplicated session serialization" entries (ipc_server.rs:17803 == state_dump.rs:377 == session_manager.rs:1481) are full `HandoffSession { .. }` literals in test fixtures. There are six test sites plus `stage_for_handoff`: ipc_server.rs:17792 and 19741, session_manager.rs:1467, handoff_tests.rs:73 and 153, state_dump.rs:356, and scribe-test/src/terminal_image_handoff.rs:704. The struct has no constructor or Default, so each must list every field.

In production the same roughly 16 metadata fields (title, icon_title, task_label, cwd, cwd_reported, context, ai_state, ai_provider_hint, ai_launch_origin, shell_tool, prompt_state, cell sizes, env ids, shell_name) are copied by hand four times: `ManagedSession`, to `LiveSession`, to `HandoffSession`, and back to `ManagedSession`.

Receipt: `git log -L` on the struct shows 8 commits since late July adding fields. Each 3-line struct change also touched handoff_tests.rs, ipc_server.rs and session_manager.rs, with one-line fixture fix-ups in state_dump.rs and scribe-test/terminal_image_handoff.rs (seen in eb74e7df, 30e0c834, 00f4e179, 59440751). lat.md/server.md:165 documents the same retention spine as something to follow by hand.

Small semantic transforms are buried in the copies: `task_label.or(codex_task_label)`, `cwd_reported.unwrap_or(true)`, `cell_width.max(1)`, and `ai_provider_hint` derived from `ai_state` on export.

**Why it matters**

Adding or changing any per-session state that must survive an upgrade needs coordinated edits in two structs, four mapping functions and six fixtures across five files and two crates. A missed mapping compiles wherever the field has a default (for example restore leaving it None) and the state silently resets on upgrade. bbd992e5 ("keep prompt and AI state across a client restart") and 9ecd0a8d ("preserve resumed sessions") fixed that kind of regression.

**What the auditor ruled out**

- Confirmed the literals are test-only apart from `stage_for_handoff`, and that co-change is real (commit stats above).
- scribe-test, a separate crate, constructs `HandoffSession`, so a helper must be pub.
- Considered `#[serde(flatten)]` for a shared sub-struct and rejected it: it would change the wire map and is fragile under rmp-serde. The proposal keeps the wire struct flat.
- lat.md documents the spine as the intended design, but not the duplication cost.

**Proposed change**

Step 1 (S, tests only). Add `impl HandoffSession { pub fn minimal(session_id, workspace_id) -> Self }` in handoff.rs (80x24, shell "shell", every Option None). Rewrite the six fixtures as `HandoffSession { <fields under test>, ..HandoffSession::minimal(id, ws) }`.

Step 2 (M). Introduce `SessionMeta` (the 16 carried fields) in session_manager.rs, held as one `meta` field by `ManagedSession` and `LiveSession` and moved whole by `start_session`. Put both mappings beside the wire struct: `HandoffSession::from_live(ids, geometry, &SessionMeta)` and `HandoffSession::meta(&self) -> SessionMeta`, containing the or/unwrap_or/max transforms. `HandoffSession` stays flat on the wire.

**Pinned by**

Existing: `environment_identity_survives_handoff_restore_and_reexport`, `handoff_restores_cwd_authority_from_current_and_prior_senders`, `handoff_ai_launch_origin_round_trips_and_restores_independently_of_hints`, `serialize_live_returns_activated_sessions` (handoff_tests.rs), and ipc_server.rs:19889-19917 (`stage_for_handoff` cwd_reported).

**Enables / depends on**

Step 1 makes finding 4's fixture generator trivial. Step 2 shrinks `LiveSession` for the ipc_server split.

**Reviewer: what was re-checked**

The fixture half is fully confirmed. `HandoffSession { .. }` full literals exist at exactly the seven sites listed: production `stage_for_handoff` (ipc_server.rs:15176) and tests at ipc_server.rs:17792 and 19741, session_manager.rs:1467, handoff_tests.rs:73 and 153, state_dump.rs:356, and scribe-test/src/terminal_image_handoff.rs:704. The struct has no constructor or Default.

Co-change is real. `git log -L` on the struct shows eb74e7df, 30e0c834, 00f4e179 and 59440751 each making a 3-6 line change in handoff.rs alongside edits to handoff_tests.rs, ipc_server.rs and session_manager.rs, plus one-line fix-ups in state_dump.rs and scribe-test/terminal_image_handoff.rs. lat.md/server.md:165 documents the retention spine as hand-followed.

The production half is weaker than claimed. Three of the four mappings are exhaustive struct literals, so the compiler forces an edit when a field is added: `restored_managed_session` (session_manager.rs:255-296), `into_managed_session` (412-443) and the `LiveSession` literal in `start_session`. The "compiles silently and resets on upgrade" risk exists only in two places: the `..` at the end of the `ManagedSession` destructure in `start_session` (ipc_server.rs:9279-9283), and a developer writing `None` on purpose.

**Reviewer: corrections**

`HandoffSession` has 26 fields, not 28 (handoff.rs:202-292).

"A missed mapping compiles wherever the field has a default" overstates it. Only the `..` destructure in `start_session` can drop a new `ManagedSession` field without a compile error.

`ManagedSession` and `LiveSession` do not hold identical metadata. `cwd_reported: bool` becomes `cwd_source: CwdSource`, and `env_window_id: Option<WindowId>` becomes `WindowId`. A shared `SessionMeta` "moved whole" does not fit without changing one side.

**Reviewer: assessment of the proposal**

Step 1 (`HandoffSession::minimal` plus struct-update syntax in the six test fixtures) removes six of the roughly nine per-field edits and is low risk. It has to be `pub` in the server lib because scribe-test builds the struct. That is a small test-support function in production code; mark it `#[doc(hidden)]` or name it as test support. No ratchet script reads these files. Only Step 1 is safely automatable.

Step 2 is not worth it as specified. The 16 fields are read through `LiveSession` at on the order of 100+ sites in ipc_server.rs (about 176 raw `.field` matches), the 21.8k-line hotspot with 123 commits. A `session.meta.x` rewrite is a wide mechanical diff with high merge-conflict cost against active work, and two fields differ in type between the structs.

A cheaper way to close the one silent-drop hole is to remove the `..` from the `start_session` destructure so a new `ManagedSession` field is a compile error there too. Moving the `or`, `unwrap_or` and `max(1)` transforms next to the wire struct as `From` helpers is optional polish.

## server-lifecycle-restore-all-or-nothing-6: Post-ACK restore is all-or-nothing: one session's dup or registration failure discards every handed-off session after the predecessor has gone

- **Lane:** stability (error design (half-applied state past the point of no return))
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 5/5, Likelihood 1/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- crates/scribe-server/src/session_manager.rs:681-723 (restore_within_cap: `?` on dup and AsyncPtyFd::new inside the per-session loop)
- `crates/scribe-server/src/main.rs:316-342 (restore_from_handoff(...)? after receive_handoff has ACKed)`
- `crates/scribe-server/src/handoff.rs:903-914 (ACK sent, then acquire_server_lock()?)`
- `crates/scribe-server/src/main.rs:263-290 (launchd path: falls back to run_normal_server, sessions already lost)`

**Evidence**

`receive_handoff` sends the ACK, which is the old server's signal to exit. Only afterwards does `run_upgrade_receiver` call `SessionManager::restore_from_handoff(&state, fds, scrollback)?`.

Inside the loop two fallible fd operations use `?`: `rustix::io::dup` (EMFILE) and `AsyncPtyFd::new` (fcntl, or reactor registration failing with ENOMEM, ENOSPC or EPERM). One failure returns Err for the whole restore. `fds` and the partly built map drop, every PTY master closes, the process exits non-zero (or, under launchd, cold-starts via `run_normal_server`), and every session is gone.

The same function already tolerates partial restore: the over-cap branch `break`s and logs, and main.rs:331-342 rebuilds the workspace tree from `pending_session_ids()` so that refused sessions are pruned.

**Why it matters**

Trigger: fd pressure or a single unusable descriptor in the successor at restore time. The successor needs 2N fds plus a baseline, and no RLIMIT handling exists (see F4).

Result: total session loss in place of one lost tab. This is the worst outcome in the product, reached through an error path that has a cheap local alternative.

**What the auditor ruled out**

- Checked whether the caller could retry or fall back: no, the predecessor exits on ACK; lat.md Socket Takeover confirms ACK is the commit point.
- Checked that partial restore is a supported contract: the test `over_cap_handoff_payload_is_truncated_at_the_cap` and the comment at main.rs:331-333.
- `apply_handoff_content` already degrades per session (decompress failure gives a blank session).
- Likelihood is low: the successor's fd need is below the sender's. This entry is about blast radius.
- Not in specs/017 or .beads.

**Proposed change**

In `restore_within_cap`, replace the two `?` with per-session handling: `let Ok(resize_fd) = dup(..) else { error!(session_id, ..); continue; }`, and the same for `AsyncPtyFd::new`. The dropped fd hangs up only that child, the slot permit is released by drop, and the existing `pending_session_ids()` filter prunes it from the workspace restore.

Keep the function's `Result` signature, or make it infallible and drop the `?` at main.rs:330.

**Pinned by**

Existing: `over_cap_handoff_payload_is_truncated_at_the_cap` (session_manager.rs:1585) and `restore_from_handoff_populates_session_manager` (handoff_tests.rs:311). New, Linux-gated: `restore_skips_a_session_whose_fd_cannot_be_registered`, passing one regular-file fd (epoll registration fails with EPERM) among valid PTY masters and asserting the others are restored.

**Reviewer: what was re-checked**

`restore_within_cap` (session_manager.rs:670-754) applies `?` to `rustix::io::dup` (711-717) and `AsyncPtyFd::new` (718-723) inside the per-session loop, so one failure drops `fds` and the partly built map.

The caller is past the commit point. `receive_handoff` sends the ACK at handoff.rs:906, and `run_upgrade_receiver` only then calls `restore_from_handoff(...)?` (main.rs:316-330) with `*handoff_committed = true`. Under launchd the error arm at main.rs:281-289 logs "managed successor cannot continue; taking normal ownership" and cold-starts via `run_normal_server`. Otherwise the process exits non-zero. lat.md/server.md:920-924 confirms ACK is what tells the old server to exit.

Partial restore is already a supported contract: the over-cap `break` at 682-689, main.rs:331-342 pruning the tree from `pending_session_ids()`, and the test `over_cap_handoff_payload_is_truncated_at_the_cap` (session_manager.rs:1585). `apply_handoff_content` already degrades per session. Not in specs/017 or .beads.

**Reviewer: corrections**

A second post-ACK `?` is `acquire_server_lock()?` at handoff.rs:912. It is cited in the locations but the proposal does not address it and cannot; that is a known limit, not an error in the finding.

"The dropped fd hangs up only that child" depends on finding 3. Shells the old server spawned later hold non-CLOEXEC master dups of this session, so closing the successor's copy may deliver no hangup and the skipped session's shell can survive as an invisible orphan.

**Reviewer: assessment of the proposal**

The change is local and correct. `continue` consumes that iteration's `owned_fd`, drops the slot permit, and the existing `pending_session_ids()` filter keeps the skipped session out of the workspace tree.

Two additions:
- On skip, send an identity-checked SIGHUP to `handoff_session.child_pid` (the logic in `signal_if_handoff_session`); do not rely on kernel hangup. See the correction above.
- Log at error with the session id and a final restored/offered count, so a systemic EMFILE (every dup fails) is visible and does not look like a clean start with zero tabs.

Keep the `Result` signature to avoid churn at main.rs:330 and in tests.

The proposed Linux-gated test is feasible: epoll registration of a regular-file fd fails with EPERM, while `set_nonblocking` on it succeeds. This changes error-path behaviour, so it is not behaviour-preserving, but it is fully unit-testable.

## server-lifecycle-fd-budget-7: MAX_SESSIONS=256 is not backed by any fd budget: about 6 fds per session against default soft limits of 1024 or 256, SCM_RIGHTS tops out at 253, and exhaustion lands on fatal or spinning paths

- **Lane:** stability (limits that do not compose (fd ownership))
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk low
- **Auditor scores:** Severity 4/5, Likelihood 2/5, confidence 3/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/session_manager.rs:39 (MAX_SESSIONS = 256)`
- `crates/scribe-server/src/session_manager.rs:387-417 (per-session fds: try_clone master, dup resize_fd, pidfd, plus the Pty's own)`
- `crates/scribe-server/src/session_manager.rs:541-542 (raw Pty not yet in PtyGuard when into_managed_session can fail)`
- `crates/scribe-server/src/handoff.rs:163-164 (MAX_FDS = 1024)`
- `crates/scribe-server/src/handoff.rs:774-788 (send_fds: all fds in one SCM_RIGHTS message)`
- `crates/scribe-server/src/ipc_server.rs:2073-2075 (local accept error: log and loop, no pause)`
- `crates/scribe-server/src/ipc_server.rs:4036-4041 (remote accept loop does pause, citing EMFILE)`
- `dist/scribe-server.service:1-17 (no LimitNOFILE)`
- `dist/macos/com.scribe.server.plist:1-45 (no SoftResourceLimits)`
- `lat.md/server.md:992-994 ("the fd limit is four times higher")`

**Evidence**

A fresh session holds six descriptors on Linux and five on macOS: alacritty `Pty.file`; the SIGCHLD `UnixStream::pair` (receiver in the Pty, sender in signal-hook: alacritty_terminal-0.26.0-rc1 tty/unix.rs:279-296); the cloned master for `AsyncPtyFd`; the `resize_fd` dup; and a pidfd on Linux.

256 sessions need about 1,536 fds. A grep for rlimit, LimitNOFILE and NumberOfFiles across crates, dist, tools and the justfile is empty, so the process runs at the service-manager default: soft 1024 under systemd user units, soft 256 under launchd. That gives a ceiling of roughly 160 sessions on Linux and roughly 40 on macOS, well below the advertised cap.

Linux also caps one SCM_RIGHTS message at 253 fds (SCM_MAX_FD). `send_fds` uses one message, so 254 to 256 sessions can never hand off, despite MAX_FDS = 1024 and the lat.md sentence.

At exhaustion the failures are not confined to a typed create refusal:
- The local accept loop spins on EMFILE with an `error!` per iteration; the remote loop was already given a 20 ms pause for this.
- An `into_managed_session` failure drops the raw `Pty` inline on a tokio worker (SIGHUP plus blocking waitpid, with no PtyGuard watchdog).
- State-dump temp-file opens fail, so crash recovery stops silently.
- A handoff accept failing with EMFILE takes finding 1(b)'s path, where every session is lost.

**Why it matters**

Trigger: a heavy user reaches about 40 sessions on macOS or about 160 on Linux, counting panes and AI tabs across windows, or leaks fds some other way.

Result: new tabs fail, and so do unrelated subsystems. One CPU spins in the accept loop. An upgrade attempted in that state can end the server with every session lost.

**What the auditor ruled out**

- Counted fds from the code paths, including the vendored alacritty source. Restored sessions need only two, so the successor's budget is smaller than the sender's.
- Searched for any limit raise or per-session fd accounting: none.
- lat.md Size Limits documents 1024 and 256 as limits but never relates them to RLIMIT_NOFILE or SCM_MAX_FD.
- specs/017 US7-1 made the cap count live sessions correctly but did not size it.
- The default soft limits (systemd 1024, launchd 256) are platform knowledge and were not measured on a running install, so confidence is 3. Not executed.

**Proposed change**

1. In `SessionManager::with_scrollback` and `restore_within_cap`, size the semaphore as `min(MAX_SESSIONS, 253, (getrlimit(NOFILE).soft - FD_RESERVE) / FDS_PER_SESSION)` using `rustix::process::getrlimit`, with named consts. A refused create is then the typed `SessionLimitReached` and never EMFILE somewhere arbitrary.
2. session_manager.rs:541: wrap immediately, `let pty = PtyGuard::new(launch.spawn_pty()?)`, and have `into_managed_session` take the guard, so its error paths tear down off-worker.
3. ipc_server.rs:2073: add the same short sleep on accept error that the remote loop has.
4. Correct MAX_FDS and lat.md Size Limits to the real SCM_RIGHTS bound, or chunk `send_fds`.

Do not simply raise the soft limit in the server: shells inherit rlimits, so any raise must be reset in the child.

**Pinned by**

Existing: `concurrent_creates_stop_exactly_at_the_session_cap`, `handoff_restored_sessions_occupy_cap_slots`, `over_cap_handoff_payload_is_truncated_at_the_cap` (session_manager.rs `tests_session_cap`). New: a unit test for the cap computation with injected rlimit values.

**Enables / depends on**

Removes the realistic trigger for findings 1(b) and 6.

**Reviewer: what was re-checked**

The code facts hold.

Per-session descriptors (6 on Linux, 5 on macOS):
- alacritty `Pty.file`, plus the SIGCHLD `UnixStream::pair` whose sender goes to signal-hook and receiver stays in the Pty (alacritty_terminal-0.26.0-rc1 tty/unix.rs:279-296)
- the `try_clone` master (session_manager.rs:397)
- the `resize_fd` dup (401)
- the pidfd from `open_child_pidfd` (417) on Linux

No limit handling: a grep for rlimit, LimitNOFILE, NumberOfFiles, SoftResourceLimits and maxfiles across crates, dist, tools and the justfile is empty. dist/scribe-server.service has no LimitNOFILE. `MAX_SESSIONS = 256` (session_manager.rs:39) is enforced only by a semaphore.

Handoff: `send_fds` (handoff.rs:774-788) puts every fd in one SCM_RIGHTS message. `MAX_FDS = 1024` is checked only on receive (997-1002). lat.md/server.md:994 says "the fd limit is four times higher".

Exhaustion paths:
- The local accept loop logs and loops on error with no pause (ipc_server.rs:2073-2075). The remote loop sleeps 20 ms and cites EMFILE (4036-4041).
- `create_session` holds a raw `Pty` between lines 541 and 542. An `into_managed_session` error drops it inline, and `Pty::drop` does kill plus a blocking `child.wait()` (tty/unix.rs:309-321) on a tokio worker.

specs/017 US7-1 (bead scribe-i79.42) made the cap count live sessions but did not size it. Not tracked elsewhere.

**Reviewer: corrections**

I did not measure the platform numbers and could not verify them from the repo: soft limit 1024 under systemd user units, 256 under launchd, and Linux SCM_MAX_FD of 253. The "about 160 / about 40 sessions" ceilings follow from those plus an estimated baseline.

The pinning claim is wrong for step 1. `concurrent_creates_stop_exactly_at_the_session_cap` asserts `admitted.len() == MAX_SESSIONS` and `limit == MAX_SESSIONS` (session_manager.rs:1524-1551). It takes permits without opening fds, so it would fail under an rlimit-derived cap on any 1024-limit CI runner. Those tests need rewriting, not just a new one added.

**Reviewer: assessment of the proposal**

Split it.

Safe and small (S):
- Add the same short sleep on accept error at ipc_server.rs:2073 that the remote loop already has.
- Wrap the spawned Pty in `PtyGuard` before any fallible step, so the error path tears down off-worker. This needs `PtyGuard` to expose the child id and master file that `into_managed_session` reads.
- Correct MAX_FDS and lat.md Size Limits, or chunk `send_fds`.

Needs a product decision (M): step 1's rlimit-derived cap silently lowers the usable cap to the low dozens on macOS, if the 256 default applies, and to about 160 on Linux. It turns an obscure failure into a typed refusal but does not give users more sessions. It also changes the `limit` value in `SessionLimitReached` and breaks the two cap tests above.

The alternative that actually restores headroom is raising the soft limit (setrlimit at startup, or LimitNOFILE / SoftResourceLimits). Shells would inherit it, because alacritty's `from_fd` gives no pre_exec hook to reset it. The auditor is right to flag that; the trade-off should be decided explicitly and not avoided by default.

Whatever is chosen, log the computed budget at startup. Not behaviour-preserving.

## Examined and found sound

- PID reuse (child_identity.rs, ipc_server.rs:9938 signal_if_handoff_session): the start-time token is captured at spawn, carried on the wire and never re-derived on restore, and unproven identities are not signalled. The remaining read-then-kill gap is documented in lat.md Defuse Strategy and is not closable without a pidfd.
- pty_guard.rs: teardown runs off-worker, the SIGKILL watchdog is on a plain OS thread and aims through a pidfd, and defuse uses ManuallyDrop. Sound and well explained. The one bypass (a raw Pty dropped on the create error path) is folded into the fd-budget finding.
- child_watch.rs: non-blocking pidfd, a WNOWAIT peek that leaves the reap to Pty::drop, and a deliberate EOF fallback for inherited children.
- session_exit.rs SessionExitGate: the exit CAS, watch-based cancel and bounded join carry a documented lock order (live_sessions before workspace_manager, neither held across an await); the code I read follows it.
- receive_handoff bind-before-ACK ordering (handoff.rs:883-912): a deliberate, documented trade-off with the remaining two-syscall window acknowledged (lat.md Socket Takeover). Not a finding.
- Receiver-side fd ownership: SCM_RIGHTS fds arrive as OwnedFd with CLOEXEC set (third_party/unix-ancillary/src/cmsg.rs), and count mismatch or truncation is rejected before the ACK, so every pre-ACK error path closes fds and leaves the old server serving.
- TransferGate (workspace_transfer.rs with handoff.rs:444-456, 737): the latch is set before the snapshot, the gate is held across the whole capture, and it is cleared on failure. Sound for the one subsystem it covers; the lack of an equivalent for PTY reads and creates is the quiesce finding.
- MAX_SESSIONS admission (SessionSlot permit travelling with the session, restore consuming slots): correct and tested. Only the size of the cap is questioned.
- Named-map handoff encoding with serde(default) for additive fields: sound for additive evolution and well documented. The gap is pinning of nested types, covered by the wire-closure finding.
- state_dump.rs dirty-gated loop and at-rest handling: generation sampled before collection, sealed with a keystore DEK, temp file plus fsync plus atomic rename. One minor race: `dump_task.abort()` does not stop an in-flight spawn_blocking write, which can rename an older snapshot over the final shutdown dump (at most about 30 s stale). Too small to list as a finding.
- workspace_manager.rs: membership is denormalised (workspaces[].sessions, session_to_workspace, session_to_window, client-reported window_trees) and restore carries a heal pass. Every mutator I read keeps the maps in step with validate-on-clone-then-commit, and the documented historical rot came from stale-client destructive closes, now refused at close_workspace. No current drift path found, so not reported.
- attach_flow.rs (first 330 lines): sink installed in buffering state before the snapshot, process-wide replay-build semaphore, exit-gate check after the wait. Careful and well reasoned despite its fix density.
- run_server_loop's 226 lines: mostly ordered wiring with accurate comments. The real problems are the fused select and success/failure conflation (finding 1), not the length.
- Clone-report pair workspace_manager.rs:1820 == scribe-client/workspace_layout.rs: both sides are in inline test code on the server side (the tests module starts at line 1597). Not a production duplication in this scope.

## Not covered

Nothing was built or run, so findings 1, 2, 3 and 7 come from reading the code plus the tokio 1.54.1, rustix 1.1.6, rmp-serde 1.3 and alacritty_terminal 0.26.0-rc1 sources. Each is cheap to confirm at runtime (a refused-handoff e2e, an output-during-upgrade e2e, `ls /proc/<shell>/fd`, `ulimit -n` of the service).

Only outlined, not read in full: session_control.rs, session_frame.rs, mirror_stream.rs, macos_proc.rs.

Partially read:
- attach_flow.rs: lines 330-623 not read.
- workspace_manager.rs: the move/swap/tab-subtree derivation (about lines 696-1095) and the roughly 1,350 lines of inline tests not read.
- session_manager.rs: the launch, shell-argv and env-restore sections (about 805-1260 and 2230-2510) not read.
- ipc_server.rs: only the handoff, reader, accept and lock functions cited.

Not examined: the client-side upgrade orchestration (wait_for_refreshed_server, macOS launchd slot switching in scribe-common/macos_launchd.rs), the Debian postinst watchdog, github_ci handoff restore, and terminal_image_handoff internals.

The systemd and launchd default soft fd limits in finding 7 are platform knowledge, not measured on an install.
