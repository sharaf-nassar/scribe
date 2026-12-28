# Audit findings: platform-cfg

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Platform divergence has three layers.

1. Clean seams (cfg at a module or paired-fn boundary): client `notification_dispatcher/`, `monitor.rs`, `native_window.rs`; server `macos_proc.rs` (`mod imp`), `child_identity.rs` (`mod platform` per OS), `updater/macos_install.rs` (`BundleSwapHost` trait, tested on any OS), `tailnet.rs` (`localapi_get` per OS); common `socket.rs` (`platform_runtime_dir`) and `macos_launchd.rs` (pure plist/slot logic cross-platform, effects macOS-gated).

2. Inline scatter:
- `scribe-client/src/server_lifecycle.rs`: 49 cfg sites, about 380 macOS-only lines, 11 commits since July of which 10 are fixes.
- `scribe-server/src/updater.rs`: 25 sites, cfg on `VerifiedAsset` fields, two `install_update` bodies.
- `scribe-client/src/x11_focus.rs`: 24 sites, cfg on every struct field and method body.
- Client `main.rs`: 20 sites, mostly `launchd_command_exit` and X11 window placement, plus 7 runtime `guess_compositor() == "X11"` checks.

3. Policy that lives outside Rust: the Linux package update path is `dist/debian/postinst` (1,244 lines of bash) plus `preinst`. It re-implements hot-reload orchestration, cold restart, client stop/relaunch and process identity, which Rust also implements for the in-app deferred restart (Linux) and for macOS (launchd slots, relay).

Service management: systemd via `systemctl` subprocesses on Linux; SMAppService/launchctl via `macos_launchd` on macOS.

CI: Ubuntu and macOS run clippy and unit tests; E2E is Linux Docker only; `just test-install` (postinst regressions) is in no workflow.

## platform-update-orchestration-1: Linux update/cold-restart policy is implemented in bash postinst and again in Rust, with a third macOS copy; the copies already disagree

- **Lane:** maintainability (change amplification / duplicated source of truth (Rust <-> shell))
- **Reviewer verdict:** Partially confirmed; value 3/5; effort L; regression risk high
- **Auditor scores:** Interest 4/5, Exposure 3/5, confidence 4/5; effort L; risk high; behaviour-preserving: no

**Locations**

- `dist/debian/postinst:712-740 (cold_restart_server)`
- `dist/debian/postinst:742-818 (pid_is_zombie, wait_for_pid_exit, save_remote_window_env, stop_client_processes)`
- `dist/debian/postinst:824-885 (spawn_upgrade_server, greps "IPC server listening")`
- `dist/debian/postinst:62-190 (scan_server_process_records and identity records)`
- `dist/debian/preinst:14-31 (process_pids_for_binary)`
- `crates/scribe-client/src/server_lifecycle.rs:1200-1245 (perform_linux_cold_restart)`
- `crates/scribe-client/src/server_lifecycle.rs:966-1000 (stop_tracked_clients)`
- `crates/scribe-client/src/server_lifecycle.rs:1138-1174 (perform_macos_cold_restart)`
- `crates/scribe-server/src/updater.rs:685-800 (install_update, linux and macos)`
- `crates/scribe-server/src/main.rs:535-551 (readiness log line)`

**Evidence**

`perform_linux_cold_restart` is a step-for-step twin of shell `cold_restart_server`: daemon-reload, stop unit, `pkill -u uid -f <server path>`, 10 x 200 ms poll, `pkill -9`, remove both sockets, reset-failed, start.

`stop_tracked_clients` plus `process_is_zombie` plus `remote_window_envs` mirror shell `stop_client_processes` plus `pid_is_zombie` plus `save_remote_window_env`.

Receipt: commit 04f52aa2 (2026-12-21) added remote-window reopen by writing the same feature twice in one commit, in `server_lifecycle.rs` (251 lines changed) and in `postinst` (21 lines), plus `updater.rs`.

Drift today:
- Client stop: Rust sends SIGTERM, waits 10 s and refuses to kill. Shell sends TERM, waits 5 x 0.2 s = 1 s, then `kill -9`. `lat.md/server.md:1172` records the SIGKILL exception but states ten seconds.
- Settle delay before relaunch: 500 ms in Rust, 1 s in shell.
- Remote-window records: shell writes them before stopping clients and leaves them on failure; Rust writes them only after every client has exited.
- Process matching uses five different rules: `pgrep -x` on comm, `pgrep/pkill -f` on path, `pgrep -f` plus a `/proc/exe` filter, a `/proc` scan with start time and hash, and macOS `pgrep -U uid -x`.
- Handoff readiness uses three mechanisms: a log grep on Linux, the active-slot marker on macOS, and socket/peer-pid polling in the client.

Fix density: `server_lifecycle.rs` has 10 fix commits out of 11 since July; `postinst` has 10 commits (6 fixes); `updater.rs` has 9 fixes.

`tests/install/postinst-regressions.sh` is referenced by no workflow and has no case for `cold_restart_server`.

**Why it matters**

Any change to update policy must be written in bash and in Rust, and again for launchd. Examples: who gets stopped, how long to wait, when to kill, what to persist for reopen, how readiness is detected. Only the Rust copy has unit tests in CI. The shell copy runs as root on the live upgrade path with no CI. A fix applied to one copy leaves the other with the old behavior, as the 1 s versus 10 s kill window shows.

**What the auditor ruled out**

`lat.md/architecture.md:418` and `lat.md/server.md:1016-1024, 1168-1180` document both paths and explicitly say `postinst` "does the same" as `stop_tracked_clients`, so the duplication is known and intended to be equivalent. The SIGKILL escalation is a recorded exception; the 1 s wait is not. `specs/022-debt-paydown/spec.md:88` lists changing the readiness grep as a non-goal of that run only. The repository's only checked-in ledger file, `.beads/interactions.jsonl`, has no entry for this. `postinst` already invokes client modes (`--vulkan-probe`), so delegating to the binary has precedent.

**Proposed change**

Make Rust the single owner and have `postinst` call it.

1. Make `finish_client_relaunch` (stop tracked PIDs, then spawn one client) compile on Linux. Its body is already built from `cfg(any(linux, macos))` helpers; only `wait_for_replacement_server` is launchd-specific.
2. Add a no-GPU client mode `--cold-restart-server` that runs the shared cold-restart policy from platform-server-lifecycle-2.
3. In `postinst`, replace `cold_restart_server` with `run_user_command "$CLIENT_BIN_PATH" --cold-restart-server`, and replace `stop_client_processes` plus `launch_user_binary` with `--relaunch-clients-after-server=unchanged:<pid@start,...>`. Keep the current shell bodies as a fallback for one release when the binary exits 2 (unknown argument, which is the case after the Vulkan-probe rollback restores an old client).
4. Add `just test-install` to the Quality workflow first, so the shell side is pinned before it moves.

A later optional step: replace the log grep with a readiness file written beside `record_active_slot`.

**Pinned by**

Existing: `server_lifecycle::tests` (`deferred_restart_signals_only_surviving_clients`, `zombie_clients_do_not_block_relaunch`, `stopping_clients_finds_remote_windows_by_environment`, `restart_failure_still_relaunches_the_client`); `tests/install/postinst-regressions.sh` (zombie case, remote env case, upgrade-log case).

Needed: a postinst regression case asserting the delegation call and its exit-2 fallback; the fake-host ordering test from platform-server-lifecycle-2.

**Enables / depends on**

Needs platform-server-lifecycle-2 (shared cold-restart policy) and platform-client-modes-4 (helper modes dispatched before the window probe). Unblocks deleting about 300 lines of process-management bash.

**Reviewer: what was re-checked**

I re-read both sides. The core duplication is real, but smaller and more deliberate than claimed, and the delegation proposal has hidden coupling.

What holds:
- dist/debian/postinst:712-740 (`cold_restart_server`) and crates/scribe-client/src/server_lifecycle.rs:1200-1245 (`perform_linux_cold_restart`) are the same sequence: daemon-reload, stop, `pkill -u uid -f path`, 10 x 200 ms poll, `pkill -9`, remove both sockets, reset-failed, start.
- postinst:742-818 mirrors server_lifecycle.rs:827-860 and 928-1000.
- Drift is real: Rust waits 10 s after SIGTERM and refuses to kill (984-988); shell waits 5 x 0.2 s then `kill -9` (799-803). Settle is 500 ms (998) versus `sleep 1` (817). Shell saves remote records before signalling (790); Rust saves after exit (991).
- The 1 s window matters now: SIGTERM is the client's flush-restore-state signal, observed on a 200 ms lifecycle tick (main.rs:1101), so postinst can SIGKILL a client mid-flush.
- Commit 04f52aa2 changed server_lifecycle.rs (251 lines), postinst (21) and updater.rs (12) together.
- tests/install/postinst-regressions.sh has zero `cold_restart` matches and is wired only to justfile:110-115, not to any workflow or `just ready`.

What is weaker than claimed:
- lat.md/server.md ("Stopping clients for a relaunch") says a survivor is not killed "except by `postinst`, which escalates to SIGKILL". The kill divergence is recorded intent; only the 1 s versus ten-second window is undocumented.
- postinst:62-190 (process identity records) and 824-885 (`spawn_upgrade_server`) have no Rust twin on Linux. They serve the fail-closed notes-cleanup gate and the `--upgrade` spawn.
- Co-change is thin: of the 10 postinst commits since July, only 04f52aa2 and the cutover 3ca897f3 also touch server_lifecycle.rs.

**Reviewer: corrections**

- The true Rust/shell twins are about 105 lines of bash (712-740 and 742-818), not about 300. Lines 62-190 and 824-885 are postinst-only.
- By subject prefix, postinst has 4 fix commits of 10 and updater.rs has 6 of 10. The scratchpad fix-density file gives 6 and 9 with a broader match.
- `finish_client_relaunch` (server_lifecycle.rs:649-687) takes `pid@start_time` clients; preinst:48 records bare PIDs, so preinst must change too.
- Rust `perform_linux_cold_restart` also runs `sync_linux_service_environment` (1208) and waits for socket readiness (1244); the shell twin does neither. That is further drift the auditor did not list.
- The SIGKILL escalation is documented as deliberate in lat.md/server.md, not accidental.

**Reviewer: assessment of the proposal**

The proposal is feasible on environment grounds: `run_user_command` (postinst:646-672) rebuilds DISPLAY, WAYLAND_DISPLAY, XDG_SESSION_TYPE and XAUTHORITY from the user manager, which is what `sync_linux_service_environment` reads. Three things it misses:

1. **Runtime-generation hash.** `compute_server_runtime_generation` (postinst:311-337) hashes the bodies of `cold_restart_server`, `launch_user_binary`, `run_user_command` and `pid_is_zombie`. Editing or deleting them changes the stamp and forces a server replacement on every machine at the next install. Moving the policy into the binary also takes it out of what the stamp covers.

2. **The shell fallback cannot be dropped after one release.** The Vulkan-probe rollback (postinst:698-700) restores whatever client was installed before, which can be arbitrarily old. Clients before 18db2d5a (2026-08-22, "reject invalid startup arguments instead of serving") open a terminal on an unknown flag, which would hang the foreground `run_user_command` and dpkg. The server cold restart is still required when the client probe fails. So the shell copy stays permanently, leaving three paths instead of two.

3. **Return-code coupling.** The notes-cleanup gate (postinst:1057-1066) depends on `cold_restart_server`'s exit status followed by `wait_for_server_process_records_exit`.

A smaller change gets most of the payoff at S effort and low risk:
- Run `just test-install` in quality.yml; it is pure bash and already has a Docker variant.
- Add a stubbed `systemctl`/`pkill` ordering case for `cold_restart_server`.
- Reconcile the client stop window: raise postinst's pre-SIGKILL wait toward 10 s, or record 1 s in lat.md.
- Pin the remote-reopen record format with one fixture read by both the shell case and `remote_dial` tests.

## platform-server-lifecycle-2: server_lifecycle.rs carries two cold-restart policies with different safety rules and shells out for process primitives the workspace already has

- **Lane:** maintainability (platform divergence: same policy twice, untested platform branch)
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/server_lifecycle.rs:1200-1245 (perform_linux_cold_restart)`
- `crates/scribe-client/src/server_lifecycle.rs:1138-1174 (perform_macos_cold_restart)`
- `crates/scribe-client/src/server_lifecycle.rs:1097-1126 (terminate_pid, macOS only)`
- `crates/scribe-client/src/server_lifecycle.rs:789-860 (listed_process_pids, process_is_alive, process_is_zombie, wait_for_process_exit)`
- `crates/scribe-client/src/server_lifecycle.rs:1069-1089 (finish_update_restart)`
- `crates/scribe-client/src/server_lifecycle.rs:188-238, 340-388 (connect paths with inline macOS refresh blocks)`
- `crates/scribe-server/src/updater.rs:803-822 (named_process_pids)`
- `crates/scribe-server/src/updater/macos_install.rs:92-199 (BundleSwapHost precedent)`

**Evidence**

The file has 49 `cfg(target_os)` sites in 1,245 production lines, 19 macOS-only items (about 380 lines), and 10 fix commits out of 11 since July.

The two cold restarts encode different invariants:
- macOS aborts on any step failure and refuses to remove sockets while a server PID survives (line 1156).
- Linux drops every `systemctl`/`pkill` result and removes both sockets unconditionally 200 ms after `pkill -9` (lines 1210-1241).

Process primitives are subprocesses with per-OS forks: `pgrep` (different flags per OS), `kill -0`, `kill -TERM`, `kill -9`, `ps -o stat=`, and a `/proc/<pid>/status` parse. The crate already depends on `nix` (signal feature enabled workspace-wide) and `sysinfo`, and uses `sysinfo` in the same file for exe, start time and environ.

`named_process_pids` in the server is a line-for-line copy of the macOS branch of `listed_process_pids`.

Neither cold-restart sequence has a test. Only pure helpers and `restart_then_relaunch` are tested, and no E2E reaches them because the containers have no systemd.

Unverified hazard: `postinst:720-722` documents that `-x` matching fails for `scribe-dev-server` (17 characters) on Linux. Rust calls `pgrep -x` with that name only on macOS, where the comm limit is 16. I could not run macOS to confirm whether Apple's `pgrep` matches the truncated name. If it does, the dev-flavor survivor guard at line 1152 would see no servers.

**Why it matters**

Changing restart safety means editing two unrelated function bodies that share no types. Examples: adding the survivor check to Linux, changing kill escalation, or adding a new socket or marker to clear. The macOS body is not compiled on the Linux development machine and has no test, so breakage surfaces only in the macOS clippy job or in the field. `docs/solutions/runtime-errors/macos-background-launchd-job-throttles-every-tab.md` states that nobody has run a signed update end to end. Each liveness poll forks `kill` (plus `ps` on macOS) every 100 ms.

**What the auditor ruled out**

`lat.md/client.md:3816-3818` documents the macOS invariant ("Any failure before that verification leaves the sockets intact"). `lat.md/architecture.md:418` describes the Linux sequence without such a rule, so the Linux leniency is described but not justified. On Linux, systemd `Restart=on-failure` with `RestartSec=1` (`dist/scribe-server.service`) masks a lock race after an early socket removal, so this is drift rather than a demonstrated outage. I found no comment explaining the choice of subprocess `kill`/`pgrep` over `nix`/`sysinfo`. `macos_install.rs` shows the team already uses a host trait to test macOS ordering on any platform.

**Proposed change**

Keep the module path `server_lifecycle` (so `tools/check-reachability.sh` still sees the same module) and convert it to a directory with private children.

1. `server_lifecycle/process.rs`: `pids_named(uid, name)`, `is_alive(pid)` (sysinfo `ProcessStatus::Zombie` counts as dead), `signal(pid, Signal)` via `nix::sys::signal::kill`, `wait_exit(pid, timeout)`. This removes the `pgrep`/`kill`/`ps` forks and the three cfg splits around them. The server's `named_process_pids` can call the same code if it moves to `scribe-common`, or stays a thin copy otherwise.
2. `server_lifecycle/cold_restart.rs`: `trait ColdRestartHost { stop_service, server_pids, terminate, clear_runtime_files, start_service, wait_ready }` and one `cold_restart(host)` function holding the invariant "never clear sockets while a server survives". Compile it under `cfg(any(unix, test))`.
3. `linux.rs` (systemd host, env sync, start) and `macos.rs` (launchd host, stale refresh, relay), each behind one `#[cfg]` on the `mod` line. `connect_or_start_server` calls a single `platform::after_connect(stream)` hook instead of two inline macOS blocks.

Step 2 tightens Linux to the macOS rule; that is the one intended behavior change.

**Pinned by**

Existing `server_lifecycle::tests` (27 tests, all on pure helpers) keep passing unchanged.

Needed: a fake-`ColdRestartHost` test asserting step order, that sockets are untouched when a PID survives, and that the client relaunch still runs after a restart error; a `process.rs` test using a real child and a zombie, modeled on `zombie_clients_do_not_block_relaunch`.

**Enables / depends on**

Prerequisite for platform-update-orchestration-1 (gives postinst one Rust entry point). Makes the macOS restart sequence testable on Linux CI.

**Reviewer: what was re-checked**

I re-read the cited code and the thesis holds, with count corrections.

- **Two safety rules.** macOS `perform_macos_cold_restart` (server_lifecycle.rs:1139-1174) propagates every step with `?` and returns Err at 1156-1160 if a server PID survives, before touching sockets. Linux (1201-1245) wraps every `systemctl`/`pkill` in `drop(...)` and removes both sockets unconditionally at 1234-1235.
- **Subprocess primitives.** `pgrep` with per-OS flags (790-816), `kill -0` (819-825), `/proc/<pid>/status` versus `ps -o stat=` (831-848), `kill -TERM` (974), `kill`/`kill -9` (1100, 1114). The same file already uses `nix` (917, 661, 580) and `sysinfo` (251, 929).
- **Cross-crate copy.** updater.rs:803-822 `named_process_pids` is a near-verbatim copy of the macOS branch of `listed_process_pids`.
- **Inline macOS blocks.** The `refresh_stale_connected_server` match is written twice, at 193-220 and 349-376, with the same four arms.
- **No test for either sequence.** The only external caller is main.rs:16666. tests/e2e has no systemd or launchd path to it.
- **Precedent.** `BundleSwapHost` (updater/macos_install.rs:92-115, gated `cfg(any(macos, test))` at updater.rs:19-20) shows the host-trait pattern is already used here.
- **Churn.** 11 commits since July, 10 with a fix prefix, mostly macOS (b0e8bec7, 33db2f54, 5cc8135d, 4db4bcf6, 9dd39c1f, c89c62d1).

The Linux leniency is drift, not a shown outage: SIGKILL leaves no survivor in practice, and `Restart=on-failure` with `RestartSec=1` (dist/scribe-server.service) covers a lock race.

**Reviewer: corrections**

- 47 `cfg(target_os)` sites in production code (lines 1-1246), 49 including the test module; not 49 in production.
- The test module has 24 `#[test]` functions, not 27. Not all are pure: `zombie_clients_do_not_block_relaunch` and `stopping_clients_finds_remote_windows_by_environment` use real processes.
- The `pgrep -x scribe-dev-server` hazard applies only to the ad hoc `Scribe Dev.app` test procedure in docs/solutions/runtime-errors/macos-background-launchd-job-throttles-every-tab.md (lines 126-131). No justfile, dist or workflow target builds a macOS dev bundle. It stays unverified here.
- The same doc (line 107) does say nobody has run a signed update end to end.

**Reviewer: assessment of the proposal**

Workable, and the ratchet is safe: tools/check-reachability.sh:188-191 and 222-225 accept `module.rs` or `module/mod.rs`, so keeping `server_lifecycle.rs` as parent with private children passes. Caveats:

1. lat.md has 4 anchors into `server_lifecycle.rs#...` (`perform_macos_cold_restart`, `stop_tracked_clients`). Moving those symbols requires updating them and running `lat check`.
2. Replacing `pgrep -x` with sysinfo enumeration changes matching semantics on macOS and cannot be validated without a Mac. Keep `pgrep` behind `pids_named` and do only the `nix::sys::signal::kill` and zombie-status swap, which is behaviour-equivalent (EPERM still reads as not alive).
3. The process-primitive swap alone has no demonstrated defect. Its justification is removing three cfg forks, not the fork cost.
4. Tightening Linux to the survivor rule makes a `pgrep -f <path>` false positive block the restart instead of being ignored. Match on the `/proc/<pid>/exe` filter that preinst:22-29 already uses when adding the check.
5. Sharing `named_process_pids` with the server means a new `scribe-common` API. Leaving the 20-line copy is acceptable.

Smallest slice with most of the payoff: a `ColdRestartHost` trait and one `cold_restart(host)` with a fake-host order test compiled under `cfg(any(unix, test))`, plus collapsing the two inline macOS refresh blocks into one function. Defer the module split.

## platform-updater-blocking-3: Both install_update branches run minutes of blocking work on a tokio worker

- **Lane:** stability (concurrency: blocking calls on async workers)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/updater.rs:182-191 (spawn_updater)`
- `crates/scribe-server/src/updater.rs:253-269 (select loop)`
- `crates/scribe-server/src/updater.rs:382-413 (try_install)`
- `crates/scribe-server/src/updater.rs:610-640 (verify_signature)`
- `crates/scribe-server/src/updater.rs:685-729 (install_update, linux)`
- `crates/scribe-server/src/updater.rs:731-800, 877-934 (install_update, wait_for_handoff, restart_server_in_place, macos)`
- `crates/scribe-server/src/main.rs:126-131 (runtime), 553-563 (root select)`

**Evidence**

`try_install` is an async fn on a `tokio::spawn`ed task. It calls two sync functions directly:
- `verify_signature`, which reads up to 1 GiB into memory.
- `install_update`.

On Linux `install_update` is `Command::new("pkexec").args(["dpkg","-i",..]).status()`. That waits for the polkit prompt (unbounded, user-paced), the unpack, and the whole postinst, which includes a 30 s readiness watchdog and a 10 s process-exit wait.

On macOS it runs `hdiutil`/`ditto`, the registration helper via `.output()`, and `wait_for_handoff`, a `std::thread::sleep(500 ms)` loop of up to 30 s.

There is no `spawn_blocking` or `block_in_place` anywhere in `updater.rs` or `updater/*.rs`. The runtime is a default `new_multi_thread()`, so the worker count equals the core count.

The comment at `updater.rs:98-103` acknowledges only that the install "hogs the select loop".

**Why it matters**

One worker thread is parked for the entire install. With N workers the server keeps running on N-1.

On a 1-vCPU host there is one worker, so every spawned task freezes while the polkit dialog is open and while postinst runs. That includes all client connection handlers and PTY reader fan-out. The successor's hot handoff must be served by this same process during that window. The handoff listener is in the root future on the main thread, but it awaits async locks that frozen tasks may hold. I did not trace whether it completes; if it does not, postinst times out after 30 s and falls to the restart-required path.

**What the auditor ruled out**

`specs/017-audit-findings-triage/spec.md` treats blocking on workers as a valid defect class (items 5 and 18) and does not list the updater. `lat.md/server.md` (Updater section) describes the staging and install steps but says nothing about where they run. I confirmed the root future (`start_ipc_server` and `run_handoff_listener`) runs under `block_on` on the main thread, which is why the multi-core case degrades rather than deadlocks.

**Proposed change**

In `try_install`, wrap the two calls:

`let verified = tokio::task::spawn_blocking(move || verify_signature(&asset_path, &sig_path)).await??;`

`let ok = tokio::task::spawn_blocking(move || install_update(&verified)).await??;`

Map `JoinError` to `ScribeError::UpdateInstallFailed`. `VerifiedAsset` is already `Send` (a `File` or a `PathBuf`). The select loop still awaits the result, so one-install-at-a-time and the manual-check timeout behave as today.

On macOS, check that the predecessor's exit after handoff does not wait on the blocking pool; keep the current exit path.

**Pinned by**

No existing test drives `try_install`. Needed: a small test that runs a stand-in blocking install through the same wrapper on a `worker_threads(1)` runtime and asserts a concurrently spawned task still makes progress.

**Reviewer: what was re-checked**

I re-read the code and every factual claim holds.

- `spawn_updater` does `tokio::spawn(run_updater_loop(..))` (updater.rs:188). The select arm at 262-264 awaits `run_install`, which awaits `try_install` (382-413).
- `try_install` calls sync `verify_signature` at 402. That reads the asset fully into memory under a 1 GiB cap (621, cap at line 28).
- It calls sync `install_update` at 410. On Linux that is `Command::new("pkexec").args(["dpkg","-i",..]).status()` (703-705), which spans the polkit prompt and the whole postinst.
- On macOS it runs the DMG swap, `.output()` on the registration helper (912-914) and `wait_for_handoff`, a `std::thread::sleep(500 ms)` loop of up to 30 s (878-895).
- grep finds no `spawn_blocking` or `block_in_place` in updater.rs or updater/*.rs.
- The runtime is a default `new_multi_thread()` (main.rs:126-129).
- specs/017 treats blocking on workers as valid (rows 5 and 18) and does not list the updater. `.beads/interactions.jsonl` has no hit for `install_update`, `try_install` or `pkexec`.

The single-worker case looks worse than reported; this is from tokio's design and I did not run it. In the multi-thread runtime the `block_on` thread does not drive the I/O or timer driver; workers do when they park. With one worker blocked in `status()`, nothing dispatches readiness. `run_handoff_listener` waits on an `AsyncFd` accept (handoff.rs:359-367), so the successor's connect is never observed. postinst's 30 s watchdog then expires and the defer flag turns it into restart-required. On a 1-worker host the in-app update could never hot-reload. On multi-core hosts the cost is one parked worker.

**Reviewer: corrections**

- The 1-vCPU outcome is not merely "may await locks held by frozen tasks": the root future's `AsyncFd` and timers get no driver at all while the only worker is blocked. This is my reading of tokio internals, unverified by execution.
- Exit after handoff is already bounded: main.rs:142-146 calls `runtime.shutdown_timeout(RUNTIME_SHUTDOWN_GRACE)` with a 5 s grace (main.rs:28). A stuck worker and a stuck blocking-pool thread are abandoned the same way, so the macOS exit-path concern is moot.
- The comment at updater.rs:98-103 is about the select loop being busy, which stays true after the fix because the arm still awaits.

**Reviewer: assessment of the proposal**

The proposal works and is the right size. Notes:

- Move the owned `PathBuf`s and the `VerifiedAsset` into the closures. `_stage` stays bound in the async fn across the await, so the staged DMG outlives the macOS install.
- On Linux the verified fd stays open because the closure owns the `VerifiedAsset`, so `/proc/<pid>/fd/<n>` remains valid for dpkg.
- The wrapper is platform-neutral because both cfg branches define `install_update`, so the Linux build checks it. The macOS branch is unchanged.
- One-install-at-a-time and `MANUAL_CHECK_TIMEOUT` behaviour are preserved because the select arm still awaits.
- It does not fix a separate circular wait: during an in-app Linux update the predecessor's updater thread sits in `dpkg` while postinst waits for that predecessor to exit (postinst:1006-1007). The 5 s shutdown grace breaks it today and will after the change.
- The suggested `worker_threads(1)` stand-in test mostly exercises tokio. It is optional.

## platform-client-modes-4: Client process modes are decided by 11 separate argv scans; the Wayland frame probe misses the helper modes and can abort an approved restart

- **Lane:** stability (invariant in convention: duplicated mode allow-lists, cfg-forked dispatch)
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Severity 2/5, Likelihood 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/main.rs:269-281 (is_known_client_argument)`
- `crates/scribe-client/src/main.rs:16612-16693 (launchd_command_exit)`
- `crates/scribe-client/src/main.rs:17268-17330 (native_window_exit, main)`
- `crates/scribe-client/src/main.rs:13420-13429 (RestartRequired primary action)`
- `crates/scribe-client/src/native_window.rs:121-135 (needs_probe)`
- `crates/scribe-client/src/native_window.rs:193-203 (relaunch_command)`
- `crates/scribe-client/src/server_lifecycle.rs:882-898 (spawn_update_restart_helper)`

**Evidence**

`main()` runs `native_window_exit()` on Linux before `launchd_command_exit()`, which is where `--finish-update-restart` is handled.

`needs_probe` exempts only `--settings`, `--vulkan-probe`, `--terminal-image-renderer-probe`, `--help` and `--version`. The windowless restart helper therefore opens a Wayland connection, does a registry roundtrip with a 2 s deadline, and may re-exec.

A probe error returns `ExitCode::FAILURE` before `init_tracing`, and the helper's stderr is `Stdio::null`. The UI has already called `request_quit_all()` once the spawn succeeded, so on that path every window closes and nothing restarts the server or relaunches a client.

The mode list exists in three places (`is_known_client_argument`, `needs_probe`, and the inline scans in `main`/`launchd_command_exit`). `std::env::args()` is scanned 10 times in `main.rs` and once in `native_window.rs`.

`launchd_command_exit` contains three `let _ = x; #[cfg(macos)] return ...; #[cfg(not(macos))] return FAILURE` forks. Linux accepts the macOS-only arguments as valid and then fails silently.

**Why it matters**

Each new non-window mode must be added to three lists, in the right order relative to the probe. `--finish-update-restart` and the three launchd/relay modes were added to one list and not to `needs_probe`.

Trigger: a native-Wayland session where the probe times out or the compositor connection fails at the moment the user approves "Restart Required". The result is a closed UI with the old server still running. The user can reopen manually. It is unlikely, because the helper inherits an environment in which the client's own probe passed.

**What the auditor ruled out**

`lat.md/client.md:10-25` and `lat.md/test.md:6412-6420` state "Only interactive Wayland terminal launches probe" and list help/version, settings and hardware/image probes as exempt. Helper modes are not interactive terminals, so their probing contradicts the documented intent. The test `only_interactive_wayland_terminals_probe_decorations` encodes the same five-flag list. On the GNOME X11 fallback the helper inherits an environment without `WAYLAND_DISPLAY` (`x11_command` removes it), so `guess_compositor()` returns "X11" and no probe runs. That is why likelihood is low.

**Proposed change**

Parse once into `enum ClientMode { Terminal { restore_child }, Settings, VulkanProbe, ImageRendererProbe, FinishUpdateRestart, RelaunchClients { .. }, RegisterLaunchdSlot(LaunchdSlot), UnregisterInactiveSlot(LaunchdSlot), Help, Version, Unknown(String) }` with `fn opens_terminal_window(&self) -> bool`.

`main` matches on it. `needs_probe` takes `&ClientMode` (or the bool) instead of re-scanning argv. Helper modes are dispatched before the native-window probe. The macOS-only variants are constructed only under `cfg(target_os = "macos")`, so Linux rejects those flags as unknown with a usage error instead of a silent FAILURE.

Keep `parse_client_args` and `main` in `main.rs` so the two ratchet scripts that read that file are unaffected.

Minimal variant if the enum is deferred: call `launchd_command_exit()` before `native_window_exit()` and add the helper flag to `needs_probe`.

**Pinned by**

Existing: `native_window::tests::only_interactive_wayland_terminals_probe_decorations`; `server_lifecycle::tests::deferred_restart_mode_bypasses_the_ui`; the `parse_client_args` tests in `main.rs`.

Needed: extend the probe test to assert `--finish-update-restart` does not probe; a table test mapping each flag to its `ClientMode`.

**Enables / depends on**

Prerequisite for the no-GPU `--cold-restart-server` mode proposed in platform-update-orchestration-1.

**Reviewer: what was re-checked**

I re-read the dispatch path and the facts hold; the failure trigger is real but very unlikely.

- **Order.** `main` (main.rs:17288-17302) runs `client_argument_exit`, then on Linux `native_window_exit`, then `init_tracing`, then `launchd_command_exit`, which handles `--finish-update-restart` at 16665.
- **Probe exemptions.** `needs_probe` (native_window.rs:121-135) exempts exactly `--settings`, `--vulkan-probe`, `--terminal-image-renderer-probe`, `--help` and `--version`. The test at 211-226 encodes the same five.
- **Abort path.** A probe Err returns FAILURE through `write_client_stderr` (main.rs:17282-17285) before tracing. The helper's stderr is `Stdio::null` (server_lifecycle.rs:888-890). `route_update_action` calls `request_quit_all()` as soon as the spawn returns Ok (main.rs:13421-13425).
- **Mode lists.** Three exist: `is_known_client_argument` (269-281), `needs_probe`, and the inline scans.
- **Scan count.** 10 `std::env::args()` scans in main.rs (lines 296, 1456, 16614, 16640, 16665, 16675, 17304, 17311, 17325, 17342) and 1 `args_os` at native_window.rs:194.
- **cfg forks.** `launchd_command_exit` has three `let _ = x; #[cfg(macos)] return ..; #[cfg(not(macos))] return FAILURE` forks (16617-16636, 16643-16662, 16677-16691).
- **Documented intent.** lat.md/client.md:14-25 and lat.md/test.md:6417 say only interactive Wayland terminal launches probe. Helper modes probing contradicts that.

Likelihood is low. On GNOME the parent client has already re-exec'd with `WAYLAND_DISPLAY` removed (native_window.rs:184), so the helper sees X11 and skips the probe. On compositors with native decorations the probe returns Wayland and the helper proceeds.

Severity is low. The UI closes and the old server and sessions stay up. No session is lost.

**Reviewer: corrections**

- "May re-exec" is not itself harmful: `x11_command` preserves all arguments (native_window.rs:176-187), and the test at 269-284 even uses `--finish-update-restart` as its sample argument. Only a probe error (connect failure, 2 s timeout, `NoNativeFrame`) aborts the helper.
- A fourth, unrelated mode-like list exists: `terminal_singleton_required([bool; 4])` (main.rs:16696, 17119).
- The existing `ClientAction` enum and `parse_client_args` (main.rs:245-267) are the natural place to extend; the proposal is not a new concept.

**Reviewer: assessment of the proposal**

The minimal fix is right, but half of the stated minimal variant should be dropped.

- **Do:** add `--finish-update-restart` to the `needs_probe` exemption (ideally via `server_lifecycle::FINISH_UPDATE_RESTART_ARG`) and extend `only_interactive_wayland_terminals_probe_decorations`. Both live in the lib crate, need no macOS code, and are covered by a unit test.
- **Do not:** move `launchd_command_exit()` ahead of `native_window_exit()`. It logs through `tracing`, so `init_tracing` would have to move too. lat.md/client.md:14 documents that the native-window step runs before tracing, and the comment at main.rs:17264-17266 says it must precede other initialisation because it execs.

For the full enum:
- `needs_probe` is in the lib (`scribe_client::native_window`) while `parse_client_args` is in the bin. Pass a bool into `relaunch_command`, or put `ClientMode` in the lib.
- Keep `parse_client_args` named and located in main.rs. lat.md anchors it (`main.rs#parse_client_args`) and both ratchets read that file.
- Constructing macOS-only variants under cfg changes the Linux exit code for those flags from 1 to 2. That is harmless, since nothing passes them on Linux.
- Flags are added rarely (4 helper modes since August), so the enum's maintainability payoff is modest. It is closer to M than S once the macOS forks and lat.md are updated.

## platform-x11-focus-5: X11FocusGuard puts cfg on every field and method body instead of at one module boundary

- **Lane:** maintainability (platform divergence: cfg on struct fields, cfg-forked bodies)
- **Reviewer verdict:** Refuted; value 1/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/x11_focus.rs:20-27 (imports)`
- `crates/scribe-client/src/x11_focus.rs:136-154 (struct with five cfg'd fields and an Infallible stand-in)`
- `crates/scribe-client/src/x11_focus.rs:156-267 (impl: each of the 7 methods is cfg-forked or cfg-gated)`
- `crates/scribe-client/src/x11_focus.rs:45-65 (xcb_window_id pair)`

**Evidence**

The file has 24 `cfg(target_os)` sites in 268 production lines, the densest in the client. Every field is gated. Off Linux the struct holds a `never: Infallible` field, and each neutral method has a second body `match self.never {}`.

Receipt: commit 7779eef0 ("make X11FocusGuard::window_id platform-neutral") exists only because the macOS clippy job rejected a caller-side fork under `unused_self`. Commits b0e8bec7 ("restore macOS client startup") and 282cef66 ("restore macOS quality checks") are the same class of macOS-only breakage found after merge.

The file has 6 commits since July, 5 of them fixes.

**Why it matters**

Adding a guard method or field means writing a Linux body plus an uninhabited body and getting both past clippy on a platform the author is not building. The macOS half is only checked by the CI macOS job.

**What the auditor ruled out**

The `Infallible` field is deliberate and documented in the struct comment (lines 147-151) and in `lat.md/client.md`: it keeps the guard uninhabited off Linux so callers need no cfg. The proposal keeps that property and only moves where the split is written. `ReactivationDebounce` and `should_reconcile_window_activation` are already platform-neutral and unit-tested, and stay put.

**Proposed change**

Keep `x11_focus.rs` for the neutral parts (`REACTIVATION_DEBOUNCE`, `should_reconcile_window_activation`, `ReactivationDebounce`, tests).

Add `x11_focus/guard_x11.rs` with the real `X11FocusGuard` and `xcb_window_id`. Add `x11_focus/guard_none.rs` with `pub enum X11FocusGuard {}`, whose methods are `match *self {}`, and the `None`-returning `xcb_window_id`.

Select one with two `#[cfg] mod` lines and a single `pub use`. This takes 24 cfg sites to 2 and leaves caller code unchanged.

**Pinned by**

Existing `x11_focus::tests` (debounce state machine) and the visual E2E that exercises the live `_NET_ACTIVE_WINDOW` path. The macOS clippy and test job is the compile check for the stub.

**Reviewer: what was re-checked**

The counts are right, but this is an anti-finding: documented design, dormant code, and a proposal that does not remove the cost it cites.

- **Counts hold.** 24 `cfg(target_os)` lines in x11_focus.rs:20-256. All five real fields are gated (137-146), with an `Infallible` stand-in at 152-153.
- **Deliberate and documented.** The struct comment (147-151) and lat.md/client.md:3403 explain the uninhabited field: callers need no cfg. Callers are indeed cfg-free (main.rs:2866, 2882, 13833).
- **The receipt points the other way.** Commit 7779eef0 fixed a caller-side fork in main.rs (`TerminalView::x11_window_id` tripping `unused_self` on macOS) by adopting the in-file forked-body pattern. That pattern is the fix, not the cause.
- **The other receipts are not about this file's shape.** 282cef66 does not touch x11_focus.rs. b0e8bec7 is the 20-file macOS bring-up that first added the cfg gates.
- **The mechanism survives the proposal.** With `guard_x11.rs` and `guard_none.rs`, a new method still needs a Linux body and an uninhabited body, and the stub still compiles only on the macOS CI job. Today each neutral method has one shared signature with a forked body; the split would hand-mirror signatures across two files, adding a way for them to drift.
- **Dormant.** Last commit 2026-09-17; 6 commits since July in a repo with 833. The rubric rejects rewriting stable code with no stability risk, and no stability risk is claimed.

**Reviewer: corrections**

- Fix commits by subject prefix: 4 of 6 (7779eef0, fcbce7e2, 33db2f54, b0e8bec7), not 5. The other two are feat commits. The scratchpad fix-density file lists 6 with a broader match.
- 282cef66 is not evidence for this file; it changes settings/singleton.rs and git_ref_watcher.rs.
- 7779eef0 was caused by a cfg fork at the caller in main.rs, and resolved by the pattern this finding wants to remove.

**Reviewer: assessment of the proposal**

It would compile and preserve behaviour, but it is a relocation of cfg lines, not a reduction in per-change work.

- lat.md anchors `x11_focus.rs#X11FocusGuard` and `x11_focus.rs#X11FocusGuard#window_id` (lat.md/client.md:3403, 3601) would break and need `lat check` fixes.
- `xcb_window_id` has about 17 callers in monitor.rs and must keep its path through a re-export.
- The non-Linux stub cannot be compiled on the Linux development machine, so validation still rests on the macOS CI job.

If anything is done, the cheap version is to merge the four import gates into one cfg-gated `use` block. I would leave the file alone.

## Examined and found sound

- client notification_dispatcher/, monitor.rs, clipboard.rs, keybindings.rs, config.rs: 1-3 cfg sites each at a function or module boundary; no shared logic forked inline.
- scribe-common/src/macos_launchd.rs: 19 cfg sites, but the pure half (plist text, slot args, marker parsing) compiles and is tested on Linux, and `dist_plist_matches_generated_launchd_plist` pins the three plist copies.
- scribe-server/src/updater/macos_install.rs: `BundleSwapHost` trait lets the mount/swap/rollback ordering run under test on any OS; this is the pattern the other macOS-only sequences should copy.
- scribe-server child_identity.rs (`mod platform` per OS), tailnet.rs (`localapi_get` per OS), scribe-common socket.rs (`platform_runtime_dir`): one seam each, single caller-facing function.
- scribe-server pty_guard.rs and child_watch.rs pidfd forks: Linux-only capability with a documented fallback. macOS reporting `ChildExit::UNKNOWN` is a stated feature gap (child_watch.rs:16-19), not a defect.
- Peer identity checks in handoff.rs:566-685, settings/singleton.rs:450-567 and server_lifecycle.rs:248-280 look like triplicates (same `/usr/bin` + current_exe allow-list, same `same_executable_path`), but they were written months apart and have not co-changed, so merging them is not justified by evidence. Side note for the architecture lens: the client reaches into `scribe_server::macos_proc` for its macOS half.
- Linux only warns on a stale server (`connected_server_staleness`) while macOS auto-refreshes on connect: documented intent in lat.md/client.md:3816, because postinst owns the Linux handoff.
- Seven runtime `gpui::guess_compositor() == "X11"` checks (main.rs, mirror_window.rs, settings/window.rs): each sits in a named, documented capability predicate; a shared enum would be tidying only.
- url_detect.rs repeats the `xdg-open`/`open` literal at three sites (1215, 1341, 1464): a nit with no co-change history.
- session_manager.rs macOS PATH baseline uses `cfg(any(target_os = "macos", test))`, so it is tested on Linux. The zsh Darwin branch is tested on both OSes via probe substitution; the bash Darwin tests are macOS-only, a minor asymmetry.
- hook_setup.rs and sys_stats.rs: one-sided features (macOS hook repair, Linux GPU and route stats) gated per function with an inert fallback; low churn.
- config.rs legacy macOS keybinding migration (1680-1830): macOS-only, tested only on macOS, 0 recent fixes; left alone as stable.

## Not covered

Nothing was built or run, and no macOS host was available. The `pgrep -x` behavior for the 17-character `scribe-dev-server` on macOS is therefore unverified.

I did not trace whether the handoff sender depends on worker-spawned tasks; this affects the single-core severity in platform-updater-blocking-3.

Not read line by line: the effectful half of `macos_launchd.rs` (lines 288-650), `updater/macos_restart.rs` beyond its outline, the tailnet macOS credential discovery, the cfg sites in `settings/window.rs`, `terminal_element.rs`, `app_shortcuts.rs`, and the first 40 lines plus 200-640 of `postinst` (config migration, notes cleanup, Vulkan probe).

Out of scope here: the Flutter app, the vendored GPUI platform code in `third_party/`, and the release and signing scripts in `dist/ci`.

Beads: only `.beads/interactions.jsonl` is checked in, so I could not confirm whether these items are tracked elsewhere.
