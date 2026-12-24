# Audit findings: server-periphery

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Server periphery = six feature islands hung off IpcServerState.

- beads_board.rs: BeadsBoardCache (Arc<tokio Mutex<HashMap<root, CacheEntry>>>, 30 s stale-while-revalidate, generation fence for writes) plus two bd subprocess runners (run_bd read, invoke_bd write), a uid-owned flock per project root, and serde parsing of bd JSON. No IpcServerState dependency; ipc_server handlers drive it.
- git_ref_watcher.rs: GitRefWatcherControl (std Mutex<Option<Running>>) -> GitRefWatcher (std Mutex<HashMap<common_dir, WatchedRepository>>) plus one std worker thread; notify/poll backends; synchronous `git` plumbing; emits PushDetected on a broadcast channel.
- github_ci.rs: single tracker task (run_tracker) owning GithubCiTracker (poll windows, detail traces, PollScheduler, token); GithubApi trait with HttpGithubApi (`gh auth token` + reqwest); publishes through ipc_server ci_replay under a documented lock order (views -> shares -> workspace manager). Handoff state is named msgpack.
- updater.rs + updater/: one select-loop task; download/verify/install; Linux pkexec dpkg, macOS bundle swap behind a BundleSwapHost trait. releases.rs: small TTL catalog.
- hook_ingress.rs: the only module here taking &IpcServerState; routes HookEvent to metadata pipeline, focused issue, or env_store.
- env_store/: EnvStoreState (one tokio Mutex over baselines/deltas/statuses/schedulers), per-session debounced persist_task, AEAD envelope + keystore (all blocking work in spawn_blocking), startup orphan GC.
- agent_api/: policy engine + generic DispatchSources; depends on ipc_server only through traits.
- config.rs: server projection of the shared config; applied at startup and on ConfigReloaded.
- stop_classifier, search_cache, clipboard_state, shell_integration: small, self-contained.

## beads-inline-dispatch-1: Beads issue-detail and issue-write run `bd` inline on the window's serial dispatch loop, stalling keystrokes for the whole window

- **Lane:** stability (concurrency-lifecycle: slow external work awaited on a serial connection loop)
- **Reviewer verdict:** Confirmed; value 4/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 4/5, confidence 5/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/ipc_server.rs:6384-6415 (run_client_message_loop: dispatch_message awaited before the next frame is read)`
- `crates/scribe-server/src/ipc_server.rs:7141-7163 (dispatch_workspace_message arms for RequestBeadsIssueDetail / BeadsIssueWrite)`
- `crates/scribe-server/src/ipc_server.rs:7365-7410 (handle_request_beads_issue_detail awaits load_issue_detail)`
- `crates/scribe-server/src/ipc_server.rs:7467-7535 (handle_beads_issue_write awaits write_issue; only the post-write refresh is spawned)`
- `crates/scribe-server/src/ipc_server.rs:7349-7363 (spawn_beads_board_refresh: the board read IS spawned)`
- `crates/scribe-server/src/beads_board.rs:689-720 (load_issue_detail: two sequential run_bd calls)`
- `crates/scribe-server/src/beads_board.rs:275-333 (write_issue_with_bd: flock, then bd show, then bd write)`
- `crates/scribe-server/src/beads_board.rs:933-942 (acquire_project_write_lock_at: blocking flock, no deadline)`
- `crates/scribe-server/src/beads_board.rs:28-29 (COMMAND_TIMEOUT 5 s, WRITE_TIMEOUT 15 s)`

**Evidence**

A local window has one connection, and run_client_message_loop reads a frame, then awaits dispatch_message to completion before reading the next. KeyInput, Resize and focus messages travel on that same loop. The board read is deliberately spawned, but the two other Beads handlers are not.

- Issue detail awaits `bd show` then `bd ready`, each with a 5 s deadline.
- Issue write awaits an unbounded flock wait, then `bd show` (5 s), then the write (15 s). The flock can be held by another window's write plus its authoritative refresh, which is four more run_bd calls.

Receipt: docs/solutions/environment/host-build-load-times-out-bd-inside-e2e.md measures `bd show` at 450-700 ms and a successful write at about 1000 ms on a quiet host, and records both paths hitting the 5 s deadline under build load (`elapsed_ms=5251`). So every card open stalls the window's input for roughly 1 s in the normal case, and 5-10 s on a loaded developer machine. A write stalls it for 1 s to 20 s, plus any lock wait.

Only these handlers are admitted for the local SingleController owner, so it is always the user's own typing connection that is blocked. PTY output is not affected.

**Why it matters**

User opens a card or drags one to another lane, then types in a terminal pane of the same window. The keystrokes sit unread in the socket until bd returns. Under host load (cargo build, a slow Dolt database, a hung bd) that is the full timeout chain.

The same shape exists for in-window CheckForUpdates (up to 20 s), a cold ListReleases (HTTP connect + read timeouts) and EnvPreflight (keyring). The comment at ipc_server.rs:12131-12134 says spawn_blocking keeps 'the dispatch loop' unblocked; it only frees the worker thread, the loop still waits.

**What the auditor ruled out**

- lat.md/client.md:1212-1216 documents that the board 'refreshes off-thread'. The detail section (1218-1240) and lat.md/server.md:826-870 describe the detail and write executors and say nothing about running them on the dispatch loop, so inline execution is not a stated design choice.
- Confirmed KeyInput is dispatched from the same dispatch_message (ipc_server.rs:7065) and that only remote connections get the remote_input::Pending side queue.
- CheckForUpdates and ListReleases from the settings window use transient sockets (ipc_server.rs:5133-5222), so the settings path does not stall a terminal; the in-window arms at 7747-7752 do.
- Not in specs/017 and no symbol hits in .beads/interactions.jsonl.

**Proposed change**

Mirror spawn_beads_board_refresh.

1. Add `spawn_beads_issue_detail(server, window_id, workspace_id, project_root, issue_id, writer)`: do the admission check (beads_detail_request_root) inline, then tokio::spawn the load_issue_detail call and the send_project_read reply. send_project_read already rechecks window/region/root at enqueue time.
2. Add `spawn_beads_issue_write(...)`: keep admission and the expected_project_root check inline, move write_issue + send_beads_write_result + refresh_after_write into one spawned task. send_beads_write_result already rechecks ownership at enqueue.
3. Put a deadline on the flock wait (wrap acquire_project_write_lock_at in tokio::time::timeout and return Failed).
4. Optionally apply the same spawn to the in-window CheckForUpdates / ListReleases / EnvPreflight arms and fix the comment at 12131.

No protocol change; replies are already correlated by workspace and issue id.

**Pinned by**

Existing: beads_detail_and_flow_reject_remote_viewers_and_mismatched_workspaces, beads_writes_require_the_shown_root_and_acknowledge_only_the_requester (ipc_server.rs:16347, 16422), beads_board.rs tests fresh_guards_are_checked_only_after_entering_the_project_lock and applied_result_retains_the_project_lock_for_authoritative_refresh, e2e func/beads-issue-write.sh. New characterization test: with the bd-write-timeout.sh fixture as bd, send BeadsIssueWrite then KeyInput on one connection and assert the PTY receives the bytes before the write result arrives.

**Enables / depends on**

Sets the rule for future request/response handlers: admission inline, external work spawned.

**Reviewer: what was re-checked**

Re-read every cited site. crates/scribe-server/src/ipc_server.rs:6401-6409 pins dispatch_message and the loop only `continue`s when it resolves, so no further frame is read meanwhile; KeyInput is an arm of the same dispatcher (7065). handle_request_beads_issue_detail awaits load_issue_detail inline (7390) and handle_beads_issue_write awaits write_issue inline (7502); only the post-write refresh is spawned (7530), while the board read is spawned (7349-7363). beads_board.rs:705-717 is two sequential run_bd calls (5 s each, COMMAND_TIMEOUT at :28); write path is blocking flock via spawn_blocking with no deadline (933-942, file.lock() at 975), then `bd show` guard (901) then the 15 s write (309). docs/solutions/environment/host-build-load-times-out-bd-inside-e2e.md confirms 450-700 ms per `bd show`, ~1000 ms per successful write, and 5251 ms under host load. lat.md/client.md:1212-1216 documents off-thread only for the board; lat.md/server.md:826-870 says nothing that makes inline execution deliberate. The board is a strip positioned over one region (lat.md/client.md:2387), so terminals in the same window stay visible and typable while a card opens. Not in specs/017 or specs/022; .beads/interactions.jsonl has no hit.

**Reviewer: corrections**

(1) The secondary claim about in-window CheckForUpdates / ListReleases / EnvPreflight is real in the server code (7747-7752, 7784, 8953-8970) but effectively unreachable from the current client: scribe-client only sends those three from the settings window over transient sockets (crates/scribe-client/src/settings/server_action.rs:43,112,164). Drop step 4 or treat it as dead-arm cleanup. (2) The comment at 12131-12136 says 'the dispatch loop is not stalled'; that is imprecise as the auditor says, but it is a comment nit. (3) handle_request_beads_epic_graph (7412) is also inline but is a pure cache read (beads_board.rs:200-207), so it is correctly excluded.

**Reviewer: assessment of the proposal**

Works, with three hidden couplings the proposal misses. (a) The existing test beads_writes_require_the_shown_root_and_acknowledge_only_the_requester (ipc_server.rs:16422) drives handle_beads_issue_write as a future and asserts `poll!(&mut pending).is_pending()` while the project lock is held; if the handler itself spawns, that test breaks. Keep an owned-context inner async fn the tests drive, and spawn it only from the dispatch arm. (b) Inline dispatch currently gives per-connection ordering: the client emits detail requests and writes in one batch (crates/scribe-client/src/main.rs:15003-15015), and two quick writes to one issue run in send order. Free tokio::spawn loses that (flock is not FIFO; a detail read can race the write). A per-window (or per-root) Beads worker task fed by an mpsc keeps order and still frees the loop; that is a safer shape than one spawn per request. (c) tokio::time::timeout around the spawn_blocking flock does not cancel the blocked thread: it stays parked until the lock frees, then drops the file. Acceptable, but a try_lock poll with a deadline is cleaner. send_project_read and send_beads_write_result already recheck ownership at enqueue, so late replies are safe; send_beads_write_result takes &ClientDispatchContext and needs an owned variant.

## git-ref-watcher-locks-2: git_ref_watcher holds two std mutexes across untimed `git` subprocesses, and async code takes the same mutexes on Tokio workers

- **Lane:** stability (concurrency-lifecycle: locks held across blocking subprocess; blocking calls on async workers)
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Severity 5/5, Likelihood 2/5, confidence 4/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- crates/scribe-server/src/git_ref_watcher.rs:600-602 (GitRefWatcherControl::watch_cwd: `running` guard lives across watcher.watch_cwd)
- crates/scribe-server/src/git_ref_watcher.rs:677-692 (GitRefWatcher::watch_cwd: git discovery, then `repositories` lock held across WatchedRepository::new)
- `crates/scribe-server/src/git_ref_watcher.rs:473-487 and 147-220 (WatchedRepository::new -> logical_snapshot: 3 git commands plus 2 per remote)`
- crates/scribe-server/src/git_ref_watcher.rs:765-769 (worker_loop: `repositories` lock held across rescan)
- `crates/scribe-server/src/git_ref_watcher.rs:819-834 (execute_git: std Command::output, no timeout)`
- crates/scribe-server/src/git_ref_watcher.rs:584-597 (set_enabled / is_running take `running`)
- `crates/scribe-server/src/git_ref_watcher.rs:695-705 (Drop: locks repositories, joins the worker)`
- `crates/scribe-server/src/ipc_server.rs:14997-15008 (observe_git_repository: is_running() called before spawn_blocking)`
- `crates/scribe-server/src/ipc_server.rs:11646-11663 (handle_config_reloaded: set_enabled called while holding live_sessions.read())`
- `crates/scribe-server/src/github_ci.rs:1674-1682 (run_tracker: is_running / take_event_receiver in the async loop)`

**Evidence**

Lock structure: `running` (std Mutex) -> `repositories` (std Mutex).

- watch_cwd holds `running` for the whole call, which runs `git rev-parse` and, for a new repository, the full logical_snapshot (two for-each-ref passes, `git remote`, then config + get-url per remote), the latter also under `repositories`.
- The worker thread holds `repositories` across the same logical_snapshot on every debounced rescan.
- execute_git has no deadline.

Async callers of those mutexes: observe_git_repository calls is_running() on the calling task's worker for every CwdChanged (send_metadata_event runs on the PTY reader) and for every session creation; run_tracker calls is_running() each loop; handle_config_reloaded calls set_enabled() while holding the live_sessions read guard, and on disable that drops GitRefWatcher, whose Drop locks `repositories` and joins the worker.

lat.md/server.md:347 states the intent: 'Registration runs on the blocking pool, never a PTY reader's Tokio worker.' The is_running() pre-check breaks that under contention. The module has 4 fix commits in 6.

**Why it matters**

Normal case: after a handoff or with many tabs in one large repository, N queued watch_cwd calls serialize on `running`; any `cd` in any tab parks its PTY reader's worker in is_running() until the queue drains (each new-repo scan is several git spawns; for-each-ref over a large ref set is slow).

Failure case (github_ci.enabled = true, which is opt-in): one tab's cwd is on a stalled network or FUSE mount, so `git -C <cwd> rev-parse` never returns. `running` is then held forever. Every later CwdChanged on any session blocks one Tokio worker permanently in is_running(); after worker_threads such events the runtime is dead and every terminal freezes. A config reload that toggles the feature blocks in set_enabled while holding live_sessions.read(), which stops session create/close.

**What the auditor ruled out**

- Read lat.md 'Git Push Detection' (server.md:343-359): it promises off-worker registration and documents 'Live disable drops and joins the worker', but does not mention that the join runs on an async task under a registry lock.
- Confirmed watch_cwd and retain_cwds callers use spawn_blocking (ipc_server.rs:15003, 11181); the problem is the shared mutex, not those calls.
- Confirmed Command::output gives the child a null stdin, so git cannot block on a prompt; the hang needs a stalled filesystem or a wrapper.
- github_ci defaults off (scribe-common config.rs:2592), which is why likelihood is scored low.
- Not in specs/017; no hits in .beads/interactions.jsonl.

**Proposed change**

1. Make is_running lock-free: add `enabled: AtomicBool` to GitRefWatcherControl, written in set_enabled/new.
2. Stop holding `running` across git: store `Arc<GitRefWatcher>` in RunningGitRefWatcher, clone it out under the lock, drop the guard, then call watch_cwd.
3. Stop holding `repositories` across git: in GitRefWatcher::watch_cwd and WatchedRepository::rescan, clone the Repository under the lock, run logical_snapshot unlocked, re-lock to install the snapshot and compute detect_pushes (split `rescan` into `plan` / `apply`).
4. Give execute_git a deadline (spawn, reader threads or a bounded helper, kill on expiry) and add a `GitRefWatchError::GitTimedOut` variant.
5. In handle_config_reloaded, move the disable transition (the Drop + join) to spawn_blocking and call it after the live_sessions guard is released.

Steps 1, 2 and 5 are small and remove the server-wide freeze on their own; 3 and 4 remove the per-repository stall.

**Pinned by**

Existing: live_disable_stops_ref_watching, live_reenable_notifies_consumer_and_offers_a_fresh_receiver, shared_watches_follow_checked_out_branches_and_release_inactive_roots, watcher_debounces_ref_burst_into_one_push_event (git_ref_watcher.rs:1108-1332). New: a test that points the watcher at a fake `git` that sleeps and asserts is_running() and set_enabled() return within a bound.

**Enables / depends on**

Step 4 can reuse the bounded subprocess runner proposed in bd-runner-dup-6.

**Reviewer: what was re-checked**

Re-read crates/scribe-server/src/git_ref_watcher.rs. GitRefWatcherControl::watch_cwd (600-602) keeps the `running` MutexGuard temporary alive across running.watcher.watch_cwd; GitRefWatcher::watch_cwd (677-692) runs Repository::discover (`git rev-parse`, 74-85) then holds `repositories` across WatchedRepository::new -> logical_snapshot (485; two for-each-ref, `git remote`, config + get-url per remote at 155-204). worker_loop holds `repositories` across rescan (767-769). execute_git is std Command::output with no deadline (819-834). Async callers: observe_git_repository calls is_running() before spawn_blocking (ipc_server.rs:14998) and is reached from send_metadata_event on CwdChanged (15060) and session creation (9356); handle_config_reloaded calls set_enabled (11663) while the live_sessions read guard `sessions` taken at 11643 is still held (dropped at 11671); run_tracker calls is_running() each loop (github_ci.rs:1674). Drop locks repositories and joins the worker (695-705). lat.md/server.md 'Git Push Detection' promises 'Registration runs on the blocking pool, never a PTY reader's Tokio worker', which the is_running() pre-check violates under contention. History: 6 commits, 4 fix commits. Feature defaults off, so likelihood 2 is fair; severity 4-5 for the hung-git case is reasoned, not reproduced. Not tracked in specs/017, specs/022 or .beads.

**Reviewer: corrections**

No factual errors found. Additions: retain_cwds (606-625) is spawned every 30 s on the blocking pool (ipc_server.rs:11181) and takes the same two locks, so a hung git also accumulates one parked blocking thread per sweep. Lock order is consistent (running -> repositories; the worker never takes `running`), so this is stall, not deadlock.

**Reviewer: assessment of the proposal**

Sound, but there is a much smaller first step the auditor missed: github_ci.rs:48-54 already has a lock-free process-wide AtomicBool (github_ci_enabled()), set in the same reload path one line before set_enabled (ipc_server.rs:11662). Using it for the pre-check in observe_git_repository removes the PTY-reader stall with a one-line change (it differs from is_running() only when the watcher failed to start, in which case watch_cwd returns Ok(false) on the blocking pool anyway). Steps 1, 2 and 5 are then small and safe. Step 3 has a hidden invariant: today the worker blocks on `repositories` until a new WatchedRepository is inserted, so a ref change that lands between watch install and insertion is still rescanned; if the snapshot is taken unlocked, the 250 ms debounce can fire while the repository is unregistered and the event is dropped at 777-779 ('git ref event for unregistered repository'). The comment at 484 ('Install watches before taking the baseline so registration has no blind spot') is the invariant to preserve; also two concurrent watch_cwd for one new repo would both build watch backends and need a re-check on insert. Step 4 needs a non-tokio bounded runner since these run on std threads. Do 1/2/5 (plus the atomic pre-check) first; treat 3/4 as a separate change.

## env-store-forget-3: env_store never forgets a closed session: forget_session is test-only, so plaintext baselines and persist tasks live for the server's lifetime

- **Lane:** stability (lifecycle: unwired cleanup, leaked tasks, late write after delete)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 3/5, confidence 5/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/env_store/mod.rs:186-209 (forget_session, #[cfg(test)], doc: 'Will be wired into the session-close path once that integration lands')`
- `crates/scribe-server/src/env_store/mod.rs:103-116 (EnvStoreInner: baselines, deltas, statuses, schedulers)`
- `crates/scribe-server/src/env_store/mod.rs:337-357 (scheduler_for: spawns persist_task per session)`
- `crates/scribe-server/src/env_store/mod.rs:375-432 (persist_task: exits only when its sender is dropped; writes the envelope when the debounce fires)`
- `crates/scribe-server/src/ipc_server.rs:10052-10069 (CloseSession: deletes the on-disk envelope, never touches env_store)`
- `crates/scribe-server/src/ipc_server.rs:8134, 8934, 11812 (the only production drop_scheduler calls: window transfers and the disable transition)`
- `crates/scribe-server/src/hook_ingress.rs:297-301 (baseline = the shell's full exported environment)`

**Evidence**

Exhaustive grep: `baselines.remove` appears only inside the test-only forget_session; production code calls drop_scheduler in three places (two transfer paths, one feature-disable path) and nowhere on session close or exit.

So with env persistence enabled, every session ever created leaves behind, until the server process ends:
- its StartupBaseline, which is the complete exported environment in plaintext (tokens and keys included),
- its working delta and status entry,
- and, once any delta was scheduled, an unbounded sender plus a parked persist_task holding an Arc to the store.

The server is designed to run for weeks (zero-downtime handoff), and AI tabs create sessions at a high rate. The doc comment has said the wiring is pending since the feature landed (b6b17f7f, 2026-05-19).

**Why it matters**

Two effects.

1. Unbounded growth: memory and one idle task per closed session, and closed sessions' secrets stay resident in the server.
2. Late write: CloseSession deletes the envelope, but an armed 100 ms debounce still fires afterwards, finds the never-removed delta, and writes the envelope (and its keystore DEK) back for a session that no longer exists. The comment at ipc_server.rs:10052-10056 assumes the opposite ('safe ... when the persist scheduler had not yet flushed a first write'). The orphan is only reclaimed by the startup GC after its retention period. The window is narrow (env change within 100 ms of close), so this part is low likelihood.

**What the auditor ruled out**

- Grepped every `env_store.` call and every `baselines`/`deltas`/`schedulers` removal in the crate: no close or exit path.
- Read gc.rs header: it sweeps on-disk envelopes at startup only; it does not touch in-memory state.
- Feature is off by default (EnvStoreState doc, 'disabled by default'), so only opted-in users are affected; scores reflect that.
- No mention in specs/017 or .beads/interactions.jsonl.
- I traced the CloseSession path; the shell-exits-by-itself path was checked only by the crate-wide grep (no env_store cleanup call exists there either).

**Proposed change**

1. Remove `#[cfg(test)]` from EnvStoreState::forget_session.
2. Call `server.env_store.forget_session(session_id).await` in the close protocol immediately before the envelope delete at ipc_server.rs:10057, and in the PTY-exit removal path, so the scheduler is dropped (persist_task exits) before the file is removed.
3. In persist_task, after the debounce fires, skip the write when the session has no baseline any more (current_delta already returns None once forgotten, so this falls out of step 1-2).
4. Fix the stale comment at ipc_server.rs:10052.

**Pinned by**

Existing env_store/mod.rs test around line 607 already exercises forget_session. New: close a session with an armed debounce and assert (a) no envelope file exists 200 ms later and (b) has_baseline is false; hook_ingress env_changed_tests give the fixture shape.

**Reviewer: what was re-checked**

Re-read crates/scribe-server/src/env_store/mod.rs: forget_session is #[cfg(test)] (193-209) with the doc 'Will be wired into the session-close path once that integration lands'; EnvStoreInner holds baselines/deltas/statuses/schedulers (103-116); scheduler_for spawns persist_task per session (337-357); persist_task exits only on channel close (389-405) and on debounce fire writes whenever current_delta is Some (421-432). Exhaustive grep over crates/scribe-server/src: baselines.remove appears only in forget_session; production drop_scheduler calls are exactly ipc_server.rs:8134, 8934 (transfers) and 11812 (disable transition). CloseSession deletes the envelope (10057-10058) and never touches env_store; its comment (10052-10056) assumes an unflushed scheduler is harmless. hook_ingress.rs:296-301 stores the raw full exported environment as the baseline. gc.rs header confirms the sweep is startup-only and disk-only, with a 30-day ORPHAN_RETENTION. No mention in specs/, lat.md, docs/ or .beads of forget_session.

**Reviewer: corrections**

'For the server's lifetime' means per server process: env_store is in-memory and is not carried across a handoff (mod.rs:143-146 notes a handoff-restored session never re-emits a baseline), so every upgrade/handoff resets the leak. Per-session cost is one environment's worth of strings (a few KB) plus one parked task only for sessions that ever scheduled a delta, so growth is slow; the stronger points are resident plaintext secrets of closed sessions and the late re-write of a deleted envelope (which then survives up to 30 days until startup GC). The late-write window needs an env delta within 100 ms before close, so it is rare. Feature is off by default.

**Reviewer: assessment of the proposal**

Correct and minimal. Ordering matters: call forget_session before delete_envelope so the scheduler sender is dropped first; even then a persist_task already inside store::write_envelope can finish after the delete, so the fully tight version either re-checks has_baseline after the write or accepts that residual race. Must not be called on the transfer paths (8134, 8934), which intentionally keep baseline + delta and only rebind the scheduler. The self-exit path needs the same call; find the single SessionExited funnel referenced at ipc_server.rs:10071-10075 rather than adding it at each removal site. Removing #[cfg(test)] is compile-checked; the behavior change is cleanup only.

## updater-blocking-install-4: The updater verifies and installs synchronously on a Tokio worker, including the pkexec prompt and the wait for its own handoff

- **Lane:** stability (concurrency-lifecycle: blocking calls on async workers)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 4/5, Likelihood 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/updater.rs:382-413 (try_install: verify_signature and install_update called directly from the async task)`
- `crates/scribe-server/src/updater.rs:610-640 (verify_signature: synchronous read of the whole asset, up to 1 GiB, then verify)`
- `crates/scribe-server/src/updater.rs:685-729 (Linux install_update: std Command pkexec dpkg -i .status())`
- `crates/scribe-server/src/updater.rs:731-800 (macOS install_update: bundle swap, hashing, relay spawn, restart_server_in_place)`
- `crates/scribe-server/src/updater.rs:877-895 (wait_for_handoff: std::thread::sleep polling for up to 30 s)`
- `crates/scribe-server/src/updater.rs:900-934 (restart_server_in_place: std Command .output())`
- `crates/scribe-server/src/updater.rs:98-103 (comment: 'a multi-minute install (which hogs the select loop)')`
- `crates/scribe-server/src/main.rs:126-129 (multi-thread runtime, default worker count)`
- dist/debian/postinst:713-736, 820-848 (postinst launches `--upgrade` and waits for the successor)

**Evidence**

run_install runs on the updater's spawned task. Inside it, with no spawn_blocking:

- Linux: `pkexec dpkg -i` is waited on with std `.status()`. That covers the polkit password dialog (user-paced) and the whole dpkg run, whose postinst starts `scribe-server --upgrade` and waits for the hot handoff that this same process has to serve on its runtime.
- macOS: hdiutil attach, bundle copy, SHA-256 of old and new binaries, the registration helper, then wait_for_handoff, which sleeps in 500 ms steps for up to 30 s while this process performs the handoff.
- Both: verify_signature reads the entire package into memory and verifies it on the worker.

The code already acknowledges the multi-minute block (MANUAL_CHECK_TIMEOUT comment). updater.rs has the highest fix density in scope: 9 fix commits in 10.

**Why it matters**

One worker thread is lost for the entire install. On a host with a single core the runtime has one worker, so every spawned task (PTY readers, client connections, the handoff itself) stops while the polkit dialog is open and during dpkg; postinst then waits on a handoff the frozen runtime cannot serve and falls back to the restart-required path. On multi-core hosts the remaining workers carry on, but the handoff, which is the most timing-sensitive operation the server has, runs with reduced capacity exactly when it is needed. Spec 017 already classed this bug family as VALID (#5 blocking waitpid on async tasks, #18 snapshot work inline).

**What the auditor ruled out**

- lat.md/server.md:1118-1128 documents the 20 s manual-check cap and the pkexec flow but not that the install blocks a runtime worker; no stated reason to stay on the worker.
- Checked main.rs: no worker_threads override, no dedicated runtime for the updater.
- The macOS side is already structured for off-thread use (BundleSwapHost is synchronous and self-contained).
- The single-core stall is reasoned from the code and postinst, not reproduced.
- Not in specs/017's 82 items; no hits in .beads/interactions.jsonl.

**Proposed change**

In try_install, wrap the two synchronous stages:

1. `let verified = tokio::task::spawn_blocking(move || verify_signature(&asset_path, &sig_path)).await` (map JoinError to UpdateInstallFailed).
2. `tokio::task::spawn_blocking(move || install_update(&verified)).await` likewise. VerifiedAsset (an fd on Linux, a path on macOS) is Send. Keep `_stage` alive across both awaits as today.

Nothing else changes: the select loop still awaits the install, so 'one install at a time' and the request_check timeout behave the same. main.rs's RUNTIME_SHUTDOWN_GRACE already bounds blocking-pool work at exit.

**Pinned by**

macos_install.rs FakeHost tests (successful_swap_releases_the_mount and siblings) pin the swap logic; macos_restart.rs tests pin slot logic; `just test-install` and the Docker install path pin the Linux flow. No unit test drives try_install end to end; add one with SCRIBE_UPDATE_API_URL pointed at a local fixture if desired.

**Reviewer: what was re-checked**

Re-read crates/scribe-server/src/updater.rs. run_updater_select_loop is a tokio::spawn'd task (188) whose install arm awaits run_install -> try_install (262-264, 356-358). try_install calls verify_signature (402) and install_update (410) directly with no spawn_blocking. verify_signature reads the whole asset into memory with std::fs (620-621, cap MAX_UPDATE_DOWNLOAD_BYTES = 1 GiB at :28) and verifies it. Linux install_update waits on `pkexec dpkg -i` via std Command::status() (703-705), which spans the polkit prompt and the whole dpkg run including postinst's `--upgrade` handoff. macOS install_update runs the bundle swap, hashing, the registration helper via .output() (912-914), and wait_for_handoff, which uses std::thread::sleep in 500 ms steps up to HOT_RELOAD_HANDOFF_TIMEOUT = 30 s (878-895). The MANUAL_CHECK_TIMEOUT comment (98-103) already acknowledges 'a multi-minute install (which hogs the select loop)'. main.rs:126-129 builds a default multi-thread runtime with no worker override. lat.md/server.md Install Flow / Manual Check sections give no reason to stay on a worker. specs/017 has the same bug family as VALID (#5 at line 94, #18 at line 114) but not this site.

**Reviewer: corrections**

Fix-commit count: by subject prefix I count 6 fix commits in the 10 touching updater.rs since July (04f52aa2, 4db4bcf6, 5cc8135d, fcbce7e2, ec52a031, 33db2f54); the shared fix-density.txt says 9 by its own (looser) matcher. Either way it is the highest-fix file in scope. The single-core total stall is reasoned, not reproduced (as the auditor says). An unverified amplifier on multi-core hosts: the broadcast(Installing) just before install_update (404-408) wakes writer tasks from this worker, and a task left in this worker's non-stealable LIFO slot would stay parked for the whole install; I did not trace send_message far enough to confirm that.

**Reviewer: assessment of the proposal**

Would work and is close to mechanical. VerifiedAsset (85-90) is a File or PathBuf, both Send + 'static, so it moves into the closure; verify_signature needs owned PathBufs. Keeping the select loop awaiting the JoinHandle preserves one-install-at-a-time and the 20 s manual-check behavior. Exit behavior is unchanged: today the blocked worker thread and tomorrow the blocking-pool thread are both bounded by runtime.shutdown_timeout(RUNTIME_SHUTDOWN_GRACE = 5 s) at main.rs:146, and the pkexec child is orphaned either way when the old server exits after handoff; the /proc/<pid>/fd path is read by dpkg during unpack, before postinst triggers the handoff, so fd lifetime is unaffected. Map JoinError to UpdateInstallFailed. No unit test drives try_install end to end and the pkexec/handoff path can only be validated on a real install (`just test-install` / a live upgrade), so compiler + clippy + cargo test alone do not prove it.

## server-config-sources-5: The server has no single owner of the current config: three mechanisms coexist, and five ad-hoc disk reads each invent their own failure fallback

- **Lane:** maintainability (duplicated source of truth / config sprawl)
- **Reviewer verdict:** Partially confirmed; value 3/5; effort M; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/config.rs:23-134 (server ScribeConfig projection, load_config, project_config)`
- `crates/scribe-server/src/ipc_server.rs:11619-11694 (handle_config_reloaded: one bespoke setter per feature)`
- `crates/scribe-server/src/ipc_server.rs:9594-9596 (load_clipboard_policy_snapshot: load_config().map(..).unwrap_or_default())`
- `crates/scribe-server/src/ipc_server.rs:11840-11858 (load_preserve_ai_scrollback_setting -> true, load_scrollback_lines_setting -> 10_000 on error)`
- `crates/scribe-server/src/ipc_server.rs:9477, 9574-9575 (the three per-session-creation call sites)`
- `crates/scribe-server/src/session_manager.rs:2234-2246 (env_persistence_enabled -> false on error)`
- `crates/scribe-server/src/hook_ingress.rs:179-193 (load_config per EnvChanged event, documented as deliberate)`
- `crates/scribe-server/src/ipc_server.rs:14474-14478 (fallback_term_color: the one user of config_snapshot)`
- `crates/scribe-common/src/config.rs:2294-2318, 2390-2423 (load_config logs at info on every call; CONFIG_SNAPSHOT cache)`
- `crates/scribe-server/src/ipc_server.rs:3901 (remote supervisor re-reads disk itself)`

**Evidence**

How server code learns a setting today:

| Mechanism | Users |
|---|---|
| Projection loaded at startup/reload, pushed through a per-feature setter | scrollback, agent policy, image switch, github_ci flag + watcher, clipboard RefreshPolicy, env persistence transition |
| Process-wide CONFIG_SNAPSHOT cache | dynamic color queries only |
| Uncached load_config() from disk | clipboard policy, preserve_ai_scrollback, scrollback_lines, env persistence (all four on every session creation), env persistence again per EnvChanged event, remote supervisor |

Each disk reader has a different fallback when the file does not parse: clipboard policy silently becomes the default (write Allow, read Prompt, no log), scrollback becomes a hard-coded 10_000 (the same literal is repeated at config.rs:56), preserve_ai_scrollback becomes true, env persistence becomes false. The reload handler, by contrast, keeps the last good values on a parse error.

Receipts: spec 017 #75 (VALID) was this class on the color-query path and was fixed by adding the snapshot cache (07d86da5), which left the other sites as they were; 49cd57d6 moved env_persistence onto the reload snapshot 'so a reload never re-reads disk for it'. config.rs has been edited once per server-visible feature (clipboard, remote, images, github_ci, agent API, env persistence).

**Why it matters**

Adding or changing one server-consumed key means editing the shared config struct, the server projection (field + Default + project_config), both startup paths in main.rs, handle_config_reloaded, and a feature-specific setter or a new disk read. New keys keep choosing differently, so 'when does this setting take effect' has three answers.

Concrete consequence today: a user who hand-edits config.toml and saves a syntax error keeps their running sessions' clipboard policy (reload is rejected), but every tab opened while the file is broken gets the default OSC 52 policy with writes allowed, without any log line, even if they had set deny.

**What the auditor ruled out**

- hook_ingress.rs:179-189 explicitly says its disk read must not be cached behind the reload path (it stops persist writes even if no client sends ConfigReloaded). I am not proposing to change that one.
- ipc_server.rs:9590-9593 documents the clipboard snapshot as 'at session-creation time' with later reloads arriving via RefreshPolicy; it does not address the parse-failure fallback.
- Checked that config_snapshot does not retain a last-good value on failure (config.rs:2396-2399), so it is not a drop-in replacement.
- The parse-failure scenario is read from the code, not reproduced.

**Proposed change**

Add a last-good cell to the server projection and read it at session creation.

1. In crates/scribe-server/src/config.rs add `pub struct CurrentConfig(std::sync::RwLock<Arc<ScribeConfig>>)` with `get() -> Arc<ScribeConfig>` and `store(ScribeConfig)`; add `clipboard_policy`, `preserve_ai_scrollback` (already in ai_terminal) to what it serves. No new dependency.
2. Put `config: Arc<CurrentConfig>` on IpcServerState; seed it in main.rs where the projection is already loaded; call `store` in handle_config_reloaded only on a successful load.
3. Replace load_clipboard_policy_snapshot, load_preserve_ai_scrollback_setting, load_scrollback_lines_setting and session_manager::env_persistence_enabled with reads of that cell; delete the four helpers and their private fallbacks.
4. Leave hook_ingress's documented disk read and the color-query snapshot alone.

Behavior change, intended: a tab opened while config.toml is unparsable inherits the last good settings instead of hard-coded defaults.

**Pinned by**

config.rs test projects_agent_api_config_for_each_reload; ipc_server.rs test near 17850 that pins the preserve_ai_scrollback default; clipboard RefreshPolicy tests near 19383. New: create a session after a failed reload and assert its ClipboardBurstState carries the previous policy.

**Enables / depends on**

Removes four disk reads and four info-level 'loading config' log lines per session creation.

**Reviewer: what was re-checked**

Re-read crates/scribe-server/src/config.rs (whole file) and each cited reader. The three mechanisms exist: projection + per-feature setters in handle_config_reloaded (ipc_server.rs:11619-11694), CONFIG_SNAPSHOT used only by fallback_term_color (14474-14478; scribe-common config.rs:2390-2416), and uncached disk reads. Per session creation there really are four uncached scribe_common::config::load_config() calls, each logging info 'loading config' (scribe-common config.rs:2314): load_clipboard_policy_snapshot (9594-9596, `.unwrap_or_default()`), load_preserve_ai_scrollback_setting -> true and load_scrollback_lines_setting -> 10_000 (11840-11858), session_manager::env_persistence_enabled -> false (2234-2246). ClipboardPolicyConfig::default is read Prompt / write Allow (scribe-common config.rs:1047-1056), and a parse error makes load_config return Err, so a tab opened while config.toml is broken does get write-Allow even if the user configured deny, while reload keeps last-good (11629-11637). That fail-open is a real defect. I also found drift the auditor did not cite: project_config clamps scrollback to MAX_SCROLLBACK_LINES = 100_000 (config.rs:83-91) but load_scrollback_lines_setting does not clamp, so a new session's shared cap can differ from the reloaded value until the next reload. The partial verdict is because two of the cited 'ad-hoc' reads are a documented, deliberate pair: hook_ingress.rs:179-193 ('Do not cache this behind the reload path') and session_manager.rs:2227-2233 ('Fails safe to false, matching the EnvChanged ingress gate'); and ipc_server.rs:3901 is the remote supervisor's own reload-path read of the projection, not an ad-hoc one.

**Reviewer: corrections**

(1) Title says five disk reads; the table lists six sites. Genuinely ad-hoc are three (clipboard, preserve_ai_scrollback, scrollback_lines), all on session creation; env_persistence at spawn and at ingress are a deliberate fail-safe pair; the remote supervisor is a reload read. (2) 'Without any log line' is only true for the clipboard helper itself: the two scrollback helpers called in the same session creation do warn on the same parse error (11844, 11854); what is missing is any signal that the clipboard policy fell back to default. (3) Spec 017 #75/#76 (lines 182-183) is the precedent as stated. (4) A test near ipc_server.rs:17847 notes that load_shared_scrollback_state seeds from the real user config, i.e. tests currently depend on the developer's config.toml, which is additional evidence for the finding.

**Reviewer: assessment of the proposal**

The last-good cell is the right shape for clipboard_policy, preserve_ai_scrollback and scrollback_lines, and it also removes the clamp drift and the test dependence on the user's config file. Do not include session_manager::env_persistence_enabled in step 3: its fail-to-false is documented to match the ingress gate, and serving last-good `true` while hook_ingress reads a broken/changed file as `false` would start the shells' snapshot machinery while the server drops every event. Either leave that reader alone or change both halves together with a spec 006 owner. Hidden cost: IpcServerState gains a field, and the inline test module constructs that state in many places, so expect fixture edits. One semantic shift to state explicitly: a session created after a config edit but before any client sends ConfigReloaded will start from the previous values and converge on reload (apply_reload_to_sessions already pushes scrollback, preserve flag and RefreshPolicy to every live session), instead of reading the new file immediately. Smaller alternative with most of the payoff: fix only the clipboard fail-open by threading the already-loaded projection's clipboard_policy to session creation.

## bd-runner-dup-6: Two copies of the bd subprocess runner, and failure classification reads a narrower error shape than the message shown to the user

- **Lane:** maintainability (duplication that must change together / stringly-typed external error parsing)
- **Reviewer verdict:** Partially confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/beads_board.rs:979-1032 (invoke_bd: write path runner)`
- `crates/scribe-server/src/beads_board.rs:1101-1172 (run_bd: read path runner plus classification)`
- `crates/scribe-server/src/beads_board.rs:1157-1166 (classification by lowercase substring on stderr or json_error(stdout))`
- crates/scribe-server/src/beads_board.rs:1174-1179 (json_error: top-level `error` only)
- `crates/scribe-server/src/beads_board.rs:1047-1099 (bd_error_message / envelope_message: data.failed[].error, data.error, bare error, either stream)`
- `crates/scribe-server/src/beads_board.rs:1748-1761 (verbatim bd failure capture: 'no issue found matching')`
- `crates/scribe-server/tests/fixtures/bd-detail-not-found.sh:2 (synthetic not-found shape)`
- `crates/scribe-server/src/github_ci.rs:362-378 (gh: a third, different subprocess discipline)`

**Evidence**

invoke_bd and run_bd repeat the same roughly 40 lines: argv prefix, current_dir, BD_JSON_ENVELOPE, PATH override, process group, piped streams, timeout around wait + two bounded reads, group kill. They differ only in `--readonly`, the timeout value and the error type. They have already had to change together: git log -S shows the PATH handling touched across 9a6f7610 ('fix: use official bd behind project write locks'), 51ad8949, ce5bcf26 and e3990c37, and the cwd rule was copied into the write path in 51ad8949.

Error reading is split in two. The message shown to users comes from bd_error_message, which understands the schema-1 envelope on either stream. The typed outcome (NoProject, IssueNotFound) comes from a substring test over stderr, or, if stderr is empty, json_error, which only understands a bare top-level `error`. The code forces envelope mode (BD_JSON_ENVELOPE=1), so an enveloped error on stdout with empty stderr classifies as a generic failure.

The IssueNotFound test requires both 'issue' and 'not found'. The only verbatim bd output in the repo for an unknown issue (the update path, test at 1750) reads 'no issue found matching', which does not contain 'not found'. The show-path fixture that pins the typed result is hand-written ('issue gone not found'), and no e2e recipe exercises a missing issue against real bd. beads_board.rs: 20 commits, 6 fixes.

**Why it matters**

Any change to how bd is launched (environment, PATH, group handling, output caps, a schema bump) has to be made twice, and a bd wording or envelope change silently turns the typed 'issue vanished' or 'no project' outcomes into an error toast or an 'Unavailable' board for every non-Beads workspace. Nothing fails at build or unit-test time because the fixtures encode Scribe's guess, not bd's output.

**What the auditor ruled out**

- e3990c37's message says 'Keep current no-project detection', so substring detection is a known, accepted stopgap for NoProject; the real no-project fixture (stderr 'Error: no beads project found') does classify correctly.
- lat.md/server.md:864-870 says the read path 'uses the same reader for its unavailable message'; true for the message, not for classification.
- I did not run bd (read-only audit), so whether real `bd show <missing>` matches the classifier is unverified; that sub-claim is the reason confidence is not 5.
- The gh and git runners are not exact clones of this code, so I am not claiming three-way copy-paste, only three disciplines.

**Proposed change**

1. Collapse to one runner: `async fn exec_bd(bd, root, argv: &[OsString], mode: BdMode { ReadOnly, Write }, timeout) -> Result<BdOutput, String>`; run_bd becomes `exec_bd(..)` + classification, run_bd_write keeps its envelope check. Delete the duplicated body in run_bd.
2. Classify from one reader: make `bd_error_message` (or a sibling `bd_error_text`) the single source for both the display string and the substring test, and delete json_error.
3. Replace the synthetic fixtures with captured real output for `bd show <missing>` and no-project, and add one missing-issue assertion to tests/e2e/func/beads-board.sh so a bd wording change fails CI.
4. Optional follow-up: lift the generic part (spawn in own group, bounded reads, deadline, group kill) to `crates/scribe-server/src/subprocess.rs` so gh and git can use it.

**Pinned by**

runs_bd_in_the_project_root_with_versioned_json_and_surfaces_its_stdout_error, recognizes_the_current_no_project_error, maps_a_missing_issue_to_typed_not_found, write_timeout_kills_the_whole_bd_process_group, timed_out_write_releases_the_project_lock, composes_every_write_verb_for_the_official_cli_without_private_guards (all in beads_board.rs tests).

**Enables / depends on**

Step 4 provides the deadline-bearing runner that git-ref-watcher-locks-2 step 4 needs.

**Reviewer: what was re-checked**

Re-read crates/scribe-server/src/beads_board.rs:979-1032 (invoke_bd) and 1101-1172 (run_bd). The launch/collect bodies are the same ~40 lines (argv prefix, current_dir, BD_JSON_ENVELOPE, PATH override, process_group(0), piped streams, timeout around wait + two read_bounded, group kill), differing only in `--readonly`, the timeout value, the error type and the timeout string. The split error reading is also as described: classification uses trimmed stderr, or json_error(stdout) which reads only a top-level `error` (1157-1166, 1174-1179), while the displayed message uses bd_error_message, which understands the schema-1 envelope on either stream (1047-1099). The only verbatim bd capture in the repo for an unknown issue (test at 1748-1761) reads 'no issue found matching', which does not contain 'not found'; the fixture that pins IssueNotFound is hand-written (tests/fixtures/bd-detail-not-found.sh: `{"error":"issue gone not found"}`), and no tests/e2e script exercises a missing issue against real bd. What does not hold is the co-change receipt: `git log -L` shows the run_bd body last changed 2026-08-14 (54031aaa) and the invoke_bd body was created 2026-08-15 (51ad8949) and touched once the same day (9a6f7610). The two copies have never been edited together after the copy was made, and neither has changed in four months. ce5bcf26 and e3990c37 predate invoke_bd. So step 1 on its own is close to the rubric's anti-finding (abstracting stable snippets with no co-change evidence); the classification gap is the part with real value, and its effect on real `bd show <missing>` is unverified (bd is not installed here and the audit is read-only).

**Reviewer: corrections**

'They have already had to change together ... across 9a6f7610, 51ad8949, ce5bcf26 and e3990c37' is wrong: 51ad8949 created the write runner as a copy and 9a6f7610 edited only that copy; the other two commits predate it. The server file's 20 commits / 6 fixes are mostly outside the runner. Also note the read runner's timeout string 'bd board query timed out' is reused for detail and guard reads (it shows up as a write failure reason in docs/solutions/environment/host-build-load-times-out-bd-inside-e2e.md), and that doc tells people to grep for it, so the string must be preserved.

**Reviewer: assessment of the proposal**

Step 1 is behavior-preserving if run_bd becomes invoke_bd(read-only mode, COMMAND_TIMEOUT, "board query") plus classification: the spawn/wait/timeout strings come out identical, and tests pin the exact argv order ('--readonly --json -C <root> ...') and both timeout strings ('bd issue write timed out' at 2516/2576). invoke_bd already has 5 parameters, so a mode flag needs a small request struct to stay under clippy's too_many_arguments. Step 2 is not behavior-preserving and has a regression path the auditor missed: NoProject is currently matched against the whole stderr text, while bd_error_message returns one chosen line (JSON message first, then the first 'Error' line). If classification moves to that single line, a no-project message on another line, or alongside a JSON message, stops matching and every non-Beads workspace flips from NotDetected to Unavailable. Classify over the union of full stderr text plus every extracted envelope message instead. Step 2 also does not fix the suspected wording gap by itself ('resolving issue: no issue found matching' still lacks 'not found'); that needs step 3's captured real output and a changed predicate, which requires running real bd. Step 4 is speculative until git/gh actually adopt it. Recommended scope: step 3 first (capture + one e2e assertion), then step 2 with the union rule; do step 1 opportunistically in the same change.

## Examined and found sound

- github_ci.rs run_tracker select!: the poll arm mutates the tracker across awaits and is dropped when a push, detail command or config change wins. Checked each await: token refresh runs in its own spawned task ('A new push cancelling a poll must not kill a refresh', also in lat.md server.md:371), scheduler.record happens before fetch so a cancelled request still counts against the 5 s cadence and hourly ceiling, and no window state is half-applied. Cancellation is by design.
- github_ci.rs / ipc_server ci_replay lock order (views -> window_shares -> workspace_manager) is documented at ci_replay.rs:96-97 and every CI path I read (publish_ci_run_delta, clear_ci_views, retire_ci_heads, attach, refresh, deliver_ci_details, apply_ci_dismissal, sync_details) follows it.
- HandoffCiWindow has #[serde(default)] fields in the middle of the struct, which would be unsafe on a positional encoding; handoff.rs:493 uses rmp_serde::to_vec_named, so it is sound.
- github_ci detail_tx is an unbounded channel, but it carries only user-driven panel interest toggles and writer drops, drained by a loop that never blocks on them; no backpressure problem.
- `gh` and `git` are launched by bare name. The macOS LaunchAgent plist sets PATH with both Homebrew prefixes (dist/macos/com.scribe.server.plist:20-21), and failure degrades to a logged 'gh is unavailable' with the feature off; not worth a finding.
- BeadsBoardCache in_flight flag is only cleared at the end of refresh(); a panic in load_board would pin it. Panics are lint-denied in this crate and the parse path returns Result throughout, so the risk is theoretical.
- BeadsBoardCache generation fence (refresh vs write) and source_generation for Flow graphs: read apply_refresh_if_current and its tests (generation_fence_discards_refreshes_started_before_a_write); coherent.
- releases.rs ReleaseCatalog: inflight flag is cleared on both outcomes of the spawned refresh, the lock is never held across the fetch, and the file has near-zero churn.
- agent_api: DispatchSources generic closures and the policy engine keep the module free of IpcServerState; the 5-variant AgentCapability mappings are exhaustive matches the compiler enforces. The clone-report hits in policy.rs (542/782) and hook_ingress.rs (855/1034, 880/956) are all inside test modules (repeated fixture setup), not production logic.
- agent_api/world.rs ShareView / WorkspaceView: their documented reason (the binary recompiling ipc_server as a second module tree) ended with f2dea99e on 2026-12-19, and the comments at world.rs:29-33, ipc_server.rs:1234-1237 and workspace_manager.rs:1506-1509 are now false. The traits still keep agent_api from importing ipc_server (which imports agent_api), so removing them would create a module cycle. Only the comments need correcting.
- hook_ingress.rs is the one periphery module that takes &IpcServerState, but it uses four fields and its env path is already split into a pure inner function tested without a server. The per-event load_config is documented as deliberate (hook_ingress.rs:179-189).
- env_store keystore/store/gc: every keyring and filesystem call is inside spawn_blocking; envelope writes are atomic private files; the startup GC requires both 'unreferenced' and 'old' before deleting.
- stop_classifier.rs, search_cache.rs, clipboard_state.rs, shell_integration.rs (production half): small, single-purpose, no shared mutable state beyond one documented mutex; desktop_isolation is correctly #[cfg(test)].
- updater macOS swap (macos_install.rs): rollback, stale-backup and detach-failure paths are covered by FakeHost tests; the logic itself looked sound. The finding is only about which thread runs it.

## Not covered

Nothing was built or run (read-only audit), so every failure scenario is derived from the code and the repo's own documents, not reproduced. I did not run `bd`, so the real wording of `bd show <missing>` is unverified.

Not read in full: github_ci.rs apply_runs / accept_push_with_views / retire logic (lines 937-1080, 1256-1500) beyond outline and the poll paths; beads_board.rs JSON parsing and Flow graph assembly (450-640, 1216-1660); git_ref_watcher.rs detect_pushes and the notify handler (222-460); agent_api/mod.rs routing internals, activity.rs, text.rs; env_store/delta.rs, envelope.rs, keystore.rs and store.rs bodies (only their spawn_blocking boundaries); updater/macos_install.rs and post_upgrade.rs bodies; releases.rs fetcher; shell_integration.rs tests. Test modules were skimmed for names only.

For the env_store finding I traced the CloseSession path; the shell-exits-by-itself removal path was covered only by a crate-wide grep showing no env_store cleanup call exists. The issue-tracker check was limited to .beads/interactions.jsonl, since the issue database itself is not in the checkout.
