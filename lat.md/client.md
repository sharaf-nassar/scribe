# Client

The scribe-client is the GPUI terminal frontend, preserving the established
IPC, binary, and session-continuity contracts after the client cutover.

[[crates/scribe-client/src/main.rs#parse_client_args]] handles `--help`, `--version`, and invalid arguments before tracing or GPUI setup, so probes cannot create a window, socket, or session. Valid special modes preserve their existing behavior.

`main` reads the arguments once, into a [[crates/scribe-client/src/client_mode.rs#ClientMode]], and every later step asks that value: the usage exit, the native-frame probe, the launchd and update helpers, the probes, the settings window and the restore fan-out. A mode that reaches the end of `main` without a branch exits with an error instead of opening a terminal. See [[test#GPUI Client Headless Suites#Client process modes]].

The regular client opens GPUI windows over the unchanged local IPC protocol. `--settings` opens the integrated settings window and `--vulkan-probe` verifies hardware or lavapipe before package relaunches.

On Linux, [[crates/scribe-client/src/main.rs#native_window_exit]] runs before
tracing, hook repair, singleton claims, or session restore. The terminal requires
an OS-owned frame: [[crates/scribe-client/src/native_window.rs#relaunch_command]]
retains Wayland when its compositor advertises native decorations, otherwise
verifies the X11 window manager and re-execs the same binary/arguments using
XWayland. The new process's `WAYLAND_DISPLAY` is removed and retained in the
private `SCRIBE_DESKTOP_WAYLAND_DISPLAY` marker. Service-environment import uses
[[crates/scribe-client/src/native_window.rs#desktop_env]] to restore that original
socket for `systemctl`, so starting a server cannot clear Wayland from the user
manager or its future shells. The desktop's session identity, launcher files,
configuration and running server remain unchanged.
A missing/unresponsive native-frame backend gives a typed startup error within
the two-second probe deadline instead of a borderless window. Only the terminal
mode probes: help/version, settings, hardware/image probes, the windowless
update-restart and launchd helpers, native X11 and headless launches do not.
A helper that probed could be stopped by a probe failure before it did its work.
Settings continues to own its designed client frame. See [[rendering#Chrome Rendering]]
and [[test#GPUI Client Headless Suites#Native window backend selection]].

The GPUI rebuild keeps `appearance.opacity`:  proves that the pinned GPUI revision opens a transparent Wayland/X11 surface and repaints root alpha live. The decision is recorded in `specs/016-gpui-client-rebuild/spikes/window-opacity-wayland-x11.md`, and  documents how the client paints it.

The follow-on image-protocol decision is recorded in `specs/016-gpui-client-rebuild/spikes/terminal-image-protocols.md`: Sixel uses `icy_sixel`, Kitty control data uses a narrowed WezTerm-derived parser, and both feed one bounded placement renderer.

## GPUI Client Spike

The cutover crate (`crates/scribe-client`) renders a live Scribe pane over the
frozen IPC protocol and builds against pinned gpui/alacritty revisions.

### Workspace Drag Edge Delivery Spike

The 2026-08-23 throwaway two-window probe tested edge drag delivery against
pinned GPUI and was removed before commit; no probe code ships in
`scribe-client`.

Full evidence is recorded in
`specs/029-workspace-drag-tearout.md#platform-input-spike-evidence-2026-08-23`.
The probe built against GPUI `f96212f2c50f54d93712fa130d6226b1ce7d76b5`.

On X11/Xvfb, an active GPUI drag received the 8 px inner-edge coordinate,
then `MouseExitEvent`, further out-of-bounds moves, re-entry, and release both
inside and outside. On the GPUI Wayland backend under nested GNOME
Shell/Mutter 46.2, the compositor retained its implicit pointer grab: the
origin window received 8 px inner-edge, negative out-of-bounds, re-entry, and
outside-release coordinates without first receiving surface leave. This is
compositor evidence, not a promise that every Wayland compositor supplies
out-of-bounds coordinates, so workspace tear-out keeps its universal inner
edge band.

On macOS 14.8.7 AppKit, GitHub Actions run
[`32667985883`](https://github.com/sharaf-nassar/scribe/actions/runs/32667985883)
matched X11: a 420 px content root delivered x=412, out-of-bounds x=452 and
x=500, re-entry x=412, 25 px-inside x=395, and an outside mouse-up at x=452.
The artifact `gpui-drag-delivery-macos-32667985883` records an ARM64 runner,
rustc 1.95.0, Xcode 15.4, CoreGraphics event access, and raw probe logs.

On all three tested backends Escape and window deactivation arrived while GPUI
still reported an active drag; the probe's handler successfully called
`stop_active_drag`. Drag lifecycle code must therefore cancel explicitly from
both hooks rather than waiting for GPUI to clear the drag. The delivery data
kept the spec's 8 px arm and >24 px disarm thresholds unchanged.

The spike is not post-implementation workspace-pill evidence. Authorized
AppKit closeout runs `32681212383` (socket length), `32683626572` (Linux
shortcuts), `32684587908` / `32685531097` (no drag frames after coordinate
correction), and `32686590501` (no `workspace drag armed` after a measured
scan) never reached the shipped pill marker. The latter confirmed two regions
and native shortcuts. Thus macOS pointer US1/US2 and the post-implementation
Wayland checklist remain unverified; only X11's registered visual suite and
the platform-neutral palette path make outcome claims. Full evidence is in
`specs/029-workspace-drag-tearout.md`. Phase-two epic `scribe-tn6m` owns
cross-window merge, tab-between-workspace drag, re-attach, and share migration;
none are inferred from this v1 pointer boundary.

### gpui-component adoption

Scribe retains bespoke chrome and revisits `gpui-component` only for isolated
new surfaces after compatibility and integration validation. The source decision
is `specs/016-gpui-client-rebuild/gpui-component-evaluation.md`.

The spike adopts Zed's display-only terminal model:  owns an alacritty `Term` plus a VTE `Processor` and holds no PTY. Server bytes enter through , which advances the processor, reports whether the frame changed visible state, and rebuilds an immutable `Content` grid snapshot.  paints that snapshot as fixed-width GPUI rows.

A background thread runs : it connects to the live server socket, splits it into read/write halves, and queues `Hello` + `ListSessions`.  attaches the first live session and hands every message to , which normalises `PtyOutput` / `SessionReplay` / `ScreenSnapshot` into raw output bytes (via the  helpers, off the drain) and forwards them as . Each committed visible batch signals [[crates/scribe-client/src/main.rs#RedrawSignal]]. Its coalesced wake reaches the GPUI foreground without a fixed redraw poll; hidden output still advances its session but requests no visible grid frame.

The dispatcher implements twenty-nine of the protocol's inbound variants, six of which it names and hands to , four more to , and three more to , so the table stays a list of routing decisions. The rest reach , which names them from the exhaustive table in , counts the drop, and logs it at `warn`. Session-scoped arms gate on the attached session inside the arm rather than in a match guard, so a frame for a background pane stays a deliberate no-op instead of being reported as unhandled. See  for the ratchet that keeps the unhandled set shrinking.

### Terminal Chrome Metadata

Only the server knows a pane's CWD, git branch, session context and env health, or a workspace's name, so the client keeps them in  — a pure store the reader writes and the view reads per frame.

 folds `CwdChanged`, `GitBranch`, `SessionContextChanged`, `EnvStatus` and `WorkspaceNamed` onto that store through , which bumps the redraw generation exactly like the AI chrome's own updater; `TitleChanged` and `IconTitleChanged` independently update OSC 0/2 window and OSC 0/1 icon titles through . Metadata is keyed by session rather than by the attached pane, so a background tab keeps its chrome warm and switching tabs repaints without a server round trip;  also adopts the CWD, branch and context the authoritative `SessionList` replays, so a reattach restores the bar instead of waiting for the next shell prompt.

### IPC Bridge

The  module carries bytes both directions over the frozen IPC protocol without adding keystroke latency or frame tearing, mirroring Zed's terminal wakeup coalescing.

Inbound:  drains the  channel with 4 ms / 100-event coalescing.  collapses a drained run into one per-pane byte buffer in first-seen order (), which  feeds through the sync-frame queue below. Because output is normalised to bytes before it enters the channel, coalescing only ever concatenates.

#### Bounded inbound queue

The channel the reader feeds is [[crates/scribe-client/src/ipc_bridge.rs#inbound_channel]], bounded at [[crates/scribe-client/src/ipc_bridge.rs#INBOUND_QUEUE_EVENTS]] events and [[crates/scribe-client/src/ipc_bridge.rs#INBOUND_QUEUE_BYTES]] of buffered output.

Both bounds are load-bearing. The event bound is the one the audit named, but events carry variable-size payloads and coalescing trades event count for bytes, so the byte ceiling is what actually flattens RSS under a `yes` firehose; one frame larger than the whole ceiling is still admitted onto an emptied queue, because refusing the newest frame would stall the pane rather than bound it.

Local admission through [[crates/scribe-client/src/ipc_bridge.rs#InboundState#admit]] coalesces a full event queue first, using [[crates/scribe-client/src/ipc_bridge.rs#coalesce]], then evicts the oldest events only when necessary. Remote admission through [[crates/scribe-client/src/ipc_bridge.rs#InboundSender#send_remote]] waits for room instead. A large replay cannot evict another pane's replay or split an image transaction and trigger more bulk traffic. The writer and watchdog remain independent.

[[crates/scribe-client/src/ipc_bridge.rs#run_drain]] applies one ordered batch at a time on the blocking pool. The next batch waits for publication, so an oversized rebuild never blocks the IPC runtime or races a subsequent update. A prompt mark alone can trigger a scrollbar repaint.

Each dropped event records its pane, and [[crates/scribe-client/src/ipc_bridge.rs#PendingResync#settle]] turns that debt into one `RequestSnapshot` per affected pane. The request waits for the queue to reach empty, so the repaint lands on a calm queue instead of being dropped in turn; a firehose that never lets the queue drain gets the request anyway after [[crates/scribe-client/src/ipc_bridge.rs#RESYNC_MAX_DELAY]]. Nothing new goes on the wire — the client detects its own overflow and repairs only the panes it lost bytes for, which is what makes the policy per-participant in a shared session.

#### Batch byte cap

[[crates/scribe-client/src/ipc_bridge.rs#collect_batch]] bounds each drain batch by payload as well as by count and time, at [[crates/scribe-client/src/ipc_bridge.rs#MAX_BATCH_BYTES]].

The count and time bounds do not bound the work a batch costs. A batch is parsed and applied in one uninterruptible pass, and 100 server frames is anywhere from a few kilobytes of shell output to 6.4 MiB of `cat` — the queue's own byte ceiling is four times the cap and a decompressed replay event is larger still — so bytes, not events, are what set how long a single drain stalls.

The cap never rejects anything. An event whose own payload exceeds it is handed to the drain alone: splitting a pane's bytes would tear its VTE stream, and dropping them would lose output the queue already accepted. [[crates/scribe-client/src/ipc_bridge.rs#InboundReceiver#recv_within]] decides the fit under the same lock that pops, so an oversize event that raced in behind a momentarily empty queue is deferred to a batch of its own rather than absorbed into one that is already near the cap.

#### A panicking batch does not close the drain

A panic while a pane's output is parsed costs that pane its grid and nothing else. The drain, the pacer and the expiry task keep running, every other pane keeps its work, and the pane that panicked is repainted from the server.

The three tasks [[crates/scribe-client/src/main.rs#spawn_drain]] starts are spawned once per window and outlive every reconnect, and what they parse is whatever a program wrote to its PTY. A panic in a pass used to end the task for good: the inbound queue closed, every pane of the window froze on its last frame while the connection stayed up and keystrokes still reached the PTYs, and only restarting the client recovered. A reconnect could not help, because the drain is not part of the connection.

The panic is contained where it happens. [[crates/scribe-client/src/main.rs#apply_batch_with]] runs each pane's operation inside [[crates/scribe-client/src/main.rs#contain_pane_panic]]: a pane whose operation panics has the rest of its operations in the batch dropped and is named in the [[crates/scribe-client/src/ipc_bridge.rs#BatchReport]] the batch returns, while every other pane's operations, before and after, are applied. Dropping the whole batch, as this first did, cost a busy healthy pane output it had no part in losing. [[crates/scribe-client/src/ipc_bridge.rs#run_drain]] still shares the apply closure with the blocking pool instead of moving it through, so a panic that escapes the per-pane containment costs one batch rather than the closure and the drain: the batch is dropped, the caller's `recover` hook runs, and every pane the batch touched is treated as having panicked. A cancelled worker, which means the runtime is going away, still ends the drain. A dropped operation is gone for good where the server does not replay it: the repair restores text, scrollback and the image scene, but a `PromptMark` lost this way is not sent again, so a command mark that was in a dropped operation is missing until the next prompt.

The hook is [[crates/scribe-client/src/main.rs#recover_from_batch_panic]]. A panic while a lock is held poisons it, and this client degrades a poisoned lock to a no-op everywhere, so three things would otherwise stay broken: the pane's own stream (frozen on its last frame), the `attached` set that a prompt-mark op holds while it parses (every later batch would resolve to no panes, and the reader thread's bookkeeping would silently stop), and the prompt-mark store. The hook clears the poison on the shared locks and drops each poisoned grid through [[crates/scribe-client/src/terminal.rs#PaneGrids#forget_poisoned]], so the next lookup mints a fresh one for the repaint to fill.

The pacer and the expiry task go through [[crates/scribe-client/src/main.rs#PaneWorker#run_pass]], whose [[crates/scribe-client/src/main.rs#present_pane_frames]] contains each pane's presenting the same way. A poisoned pane is always replaced, because its last publication keeps reporting the deadline or queued frames that woke the task.

The repair is a re-attach, not a `RequestSnapshot` ([[crates/scribe-client/src/ipc_bridge.rs#IpcSink#request_pane_repair]]). The dropped grid held the pane's committed image scene, and a snapshot request is answered with a text replay only: the server goes on believing this connection holds the scene, so every later image update is a delta against nothing. An attach is what makes the server owe the scene again. It is the frame the client already repeats for an attached session on every tab switch, it is sent with no size so the PTY is not resized, and like every attach it is followed by its `Subscribe`. The repairs are bounded per pane by [[crates/scribe-client/src/ipc_bridge.rs#PaneRepairs]], which every clone of the sink shares, so the drain and both presenting tasks count against one history ([[crates/scribe-client/src/ipc_bridge.rs#IpcSink#settle_pane_repairs]]). A repaint is itself parsed, so a pane whose server-side state is what panics the parser answers every repaint with another panic. A pane is struck only for its own panic, and only a rebuild applying to it clears its strikes; counting panics "in a row" let the ordinary output between two repaints reset the count, and the loop then ran at round-trip speed for as long as the pane produced output. The first `MAX_PANE_REPAIRS` (3) panics each get a repaint at once. After that the repaint is owed and paid when the pane next applies cleanly: once immediately, so a pane that has stopped panicking does not stay a fresh grid holding only deltas, and from then on at most once per `PANE_REPAIR_RETRY` (60 s). A presenting task stops only after more than `MAX_WORKER_PANICS` (3) panics that escaped a pane's containment, counted for the task's life.

The IPC thread itself is not joined by anything. [[crates/scribe-client/src/main.rs#IpcThreadGuard]] clears `connected` and logs if that thread unwinds, so the connection dot no longer stays lit over a window that nothing will redial. See [[test#GPUI IPC Bridge#A batch that panics does not close the drain]].

#### Bounded outbound queue

The writer channel is [[crates/scribe-client/src/ipc_bridge.rs#outbound_channel]], bounded at [[crates/scribe-client/src/ipc_bridge.rs#OUTBOUND_QUEUE_FRAMES]] frames. Admission refuses overflow; a connection change discards user input instead of replaying it.

[[crates/scribe-client/src/ipc_bridge.rs#OutboundState#admit]] refuses an incoming frame at the cap and reports the refusal. It does not evict a frame from a live connection's queue, which could leave a command missing an earlier keystroke.

A refusal raises a tear request through [[crates/scribe-client/src/ipc_bridge.rs#OutboundTear#wait]] and [[crates/scribe-client/src/ipc_bridge.rs#write_or_tear]], interrupting a wedged write. [[crates/scribe-client/src/main.rs#TerminalView#report_refused_input]] publishes admission refusals in the status bar's live region. A disconnect cannot prove whether an in-flight command executed; users must inspect the session before retrying.

[[crates/scribe-client/src/ipc_bridge.rs#OutboundReceiver#requeue]] discards uncertain key/paste frames and answers to server questions. Connection teardown runs [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#discard_connection_input]], which drops queued input and answers but keeps the last negotiated capability answer, so a window that never reconnects is not left pending. The pre-`Hello` [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#reset_session_controls]] additionally blocks new input until the new connection's `Welcome` answers. Non-input messages retain their existing requeue policy and can exceed the cap by one in-flight frame. The old stream's tear request is cleared on redial.

### Sync Frame Queueing

Between the coalescing drain and `feed_output`, a per-session [[crates/scribe-client/src/sync_frames.rs#SyncFrameQueue]] preserves `CSI ? 2026` commit boundaries so a redraw never tears a frame across IPC splits, ported from the winit client's drain path.

[[crates/scribe-client/src/sync_frames.rs#SyncFrameQueue#queue_output_frames]] runs the ported streaming splitter, which keeps raw markers intact and emits one committed frame per commit even when the terminating `l` is split across messages. [[crates/scribe-client/src/main.rs#apply_pane_op]] queues each coalesced batch and then presents exactly one committed burst through [[crates/scribe-client/src/sync_frames.rs#present_next_burst]]; once the backlog passes [[crates/scribe-client/src/sync_frames.rs#OUTPUT_FRAME_CATCH_UP_THRESHOLD]] that single call drains through to the latest frame so stale frames never pile up.

Outbound:  replaces Zed's `write_to_pty` path, enqueuing `ClientMessage::KeyInput` / `Resize` plus the session-lifecycle messages the tab shortcuts drive (`CreateSession` / `AttachSessions` / `Subscribe` / `RequestSnapshot` / `CloseSession`), the window-lifecycle frames the close dialog, the window-list poll and the focus observer raise (`CloseWindow` / `QuitAll` / `ListWindows` / `FocusChanged`), and the workspace frames the split shell raises (`CreateWorkspace` / `CloseWorkspace` / `MoveSession` / `ReportWorkspaceTree`, see ) onto the ordered IPC-writer channel drained by . The sink is independent of the inbound drain, so a keystroke is never queued behind an output firehose; because the channel is a single FIFO, a `Resize` enqueued before a `KeyInput` reaches the server first. That channel is bounded as well — see [[client#GPUI Client Spike#IPC Bridge#Bounded outbound queue]] for the all-or-nothing policy that bound runs under. The GPUI view feeds the sink from  through , which is the live entry point of the ported  rather than a table of its own.

#### Paced presentation

Pacing is what makes a burst a burst: the drain hands the grid one committed frame per redraw instead of emptying the pane's queue every batch.

Emptying it was the de-facto behaviour, and it collapsed a whole run of committed frames into one repaint: every frame was parsed, the redraw generation was bumped once, and a `CSI ? 2026` animation was shown as its last frame only. [[crates/scribe-client/src/main.rs#run_frame_pacer]] presents what pacing holds back, one burst per pane per [[crates/scribe-client/src/main.rs#REDRAW_INTERVAL]], the same minimum background-frame interval [[crates/scribe-client/src/main.rs#drive_redraws]] uses, so "one burst per redraw" is one number rather than two that can drift apart. It parks while every pane is caught up and the drain wakes it whenever a batch leaves a burst behind, so a pane that queued more than one frame never waits on the next batch to show the rest.

The pacer needs no bound of its own because the catch-up threshold already is one: a pane past it is drained through in a single pass, so a firehose is presented at the batch's own rate and only a caught-up pane is actually paced. That is also why the pacing fix is safe to make: the bursts it skips are never load-bearing for correctness, because a client that falls behind is repaired by the bounded inbound queue's `RequestSnapshot` resync rather than by replaying every intermediate frame.

A skipped burst also builds no screen. [[crates/scribe-client/src/sync_frames.rs#drain_until_frame]] advances every frame of a pass through the target's `advance_output` and publishes the snapshot once, through its `publish_content`, for the state the pass leaves behind. The frames it drains through still reach the parser — they are what the grid is made of — but the viewport projection they would each have rebuilt under the pane lock is work no redraw could ever have shown. [[crates/scribe-client/src/terminal.rs#PaneStream#rebuild]] follows the same rule: [[crates/scribe-client/src/sync_frames.rs#flush_before_rebuild]] advances the queue without publishing, then the replacement, authoritative trim, and viewport restoration produce one final snapshot.

#### Rebuild burst boundary

A whole-pane rebuild is not output and is not paced: a decoded [[protocol#Server Messages#Terminal Output#SessionReplay]] — or the same self-resetting ANSI built from a `ScreenSnapshot` — replaces the pane rather than advancing it.

It rides the inbound FIFO as its own [[crates/scribe-client/src/ipc_bridge.rs#InboundEvent]] variant, because its position in the byte stream is exactly what makes it correct: everything the server sent ahead of it is already folded into the state it carries. [[crates/scribe-client/src/ipc_bridge.rs#coalesce]] refuses to fold that variant into the output runs on either side of it, so no committed frame can span a rebuild.

[[crates/scribe-client/src/terminal.rs#PaneStream#rebuild]] then applies it as a burst boundary. [[crates/scribe-client/src/sync_frames.rs#flush_before_rebuild]] asks [[crates/scribe-client/src/sync_frames.rs#SyncFrameQueue#seal_frame_boundary]] to commit whatever the splitter still holds — an unterminated `CSI ? 2026 h` opened by earlier output would otherwise swallow the rebuild into the frame it is buffering — and advances everything already queued in arrival order without publishing. The rebuild then reaches the parser whole instead of being re-split into frames the server never emitted.

#### Synchronized-update expiry

A companion [[crates/scribe-client/src/main.rs#run_sync_expiry]] task waits on the nearest raw-frame ([[crates/scribe-client/src/sync_frames.rs#RAW_SYNC_TIMEOUT]]) or parser deadline and commits a 150 ms-expired update whose closing `l` never arrived.

[[crates/scribe-client/src/terminal.rs#PaneGrid#flush_expired_sync]] runs the parser side first and then [[crates/scribe-client/src/sync_frames.rs#SyncFrameQueue#flush_raw_timeout]], and presents the flushed frame under the same pacing every other burst is, so an expiry cannot jump the queue ahead of the frames already waiting on it. The drain task wakes the expiry task whenever a fresh sync update arms a deadline, and each presented burst bumps the shared redraw generation.

### Session Lifecycle

 ports the legacy client's reattach, reconnect, and scrollback-trim semantics onto the display-only terminal. Decode and snapshot conversion stay pure and run ahead of the drain, so a corrupt replay degrades to pane status without crashing.

 zstd-decompresses a `SessionReplay` (rejecting zero-dimension or corrupt streams as a ). The reader never runs that inflate itself: [[crates/scribe-client/src/session_lifecycle.rs#decode_replay_off_thread]] hands it to Tokio's blocking pool and awaits the result, so message order is preserved while the IPC thread's current-thread runtime stays free to drive the writer and the drain — a multi-megabyte reattach inflated inline froze keystrokes and every pane's repaint for as long as zstd ran. A blocking task that panics or is cancelled surfaces as the same `ReplayDecodeError` a corrupt payload does, so the snapshot-request fallback covers both. [[crates/scribe-common/src/screen_replay.rs#snapshot_to_ansi]] starts every new replay with RIS; [[crates/scribe-client/src/session_lifecycle.rs#ensure_replay_reset]] conditionally supplies it only for an old server's pre-RIS payload.  tracks live sessions, rebuilds the reconnect topology from `SessionList`, applies `SessionCreated` / `SessionExited`, and adopts the window id from a takeover `Welcome`.  shifts stored absolute  rows after a `TrimScrollback`; the marks themselves live in the shared  store, because the drain writes them and the key path reads them.

Every attach carries a `Subscribe` for the pane it just attached, sent through  behind the `AttachSessions` from both attach paths —  on the reader's `SessionList` / `SessionCreated` route and  on a tab switch. Order matters because  rejects a subscription for a session this connection is not attached to; the shared ordered writer channel and the server's sequential per-connection dispatch make that impossible by construction. The same authorisation covers `Resize` and `RequestSnapshot`: a tab switch that adopts a background tab's session into the focused pane attaches *before* publishing pane sizes, since a publish enqueued ahead of the attach put a denied `RequestSnapshot` ("denied for unattached session") into the window-status log. Subscribing is what makes the server run its CWD-fallback check for the newly visible pane, so a reattached tab gets its directory (and the workspace name derived from it) without waiting for the next shell prompt.

A fresh create sends that `Subscribe` and nothing else. A `CreateSession` is itself an attach — the server installs this connection's sink while it starts the session, and spawns the PTY at the geometry the request named — so [[crates/scribe-client/src/main.rs#adopt_created_session|adopt_created_session]] takes the answer up instead of re-attaching it, and only a `SessionCreated` with no create outstanding goes through [[crates/scribe-client/src/main.rs#attach_session|attach_session]]. The two are told apart by a claim on the queue the sink fills on every accepted `CreateSession`: an answer that names its request takes exactly that one through [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#claim_named_create|claim_named_create]], and an answer that names nothing takes the oldest through [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#claim_pending_create|claim_pending_create]], by the FIFO order the single ordered writer channel guarantees. See [[client#GPUI Client Spike#Session Lifecycle#Create answers are matched by launch id]]. Re-attaching instead bought a redundant full-state replay that could overwrite startup bytes already delivered, plus a re-point of a sink that was already this connection's.

The grid an attach announces is the focused pane's live one. The reader thread can measure nothing, so it used to carry the nominal 120x36 startup box for the whole life of the window: every attach drove the PTY onto that box and the next redraw drove it back, a shrink and a regrow the foreground process sees as two `SIGWINCH`es. [[crates/scribe-client/src/pane_geometry.rs#PaneGeometry#set_focused|PaneGeometry::set_focused]] mirrors the measured focused-pane size to the reader's [[crates/scribe-client/src/pane_geometry.rs#ReaderGeometry]] on every republish and [[crates/scribe-client/src/main.rs#reader_attach_size|reader_attach_size]] reads it back, so an attach — which always means "show this session in the focused pane" — names the grid that pane actually has.

 is the display-only client's resync: it owns no PTY and never replays locally, so when its pane may have drifted from the server's `Term` the only way back to a correct pane is to ask. Three live paths send it.  follows its post-font-reload `Resize` with one, because that resize raises `SIGWINCH` on the server's PTY and the client cannot derive the resulting grid itself.  sends one when a reattach replay fails to decode, turning a permanently stale tab into a repaint. [[crates/scribe-client/src/ipc_bridge.rs#PendingResync#settle]] sends one per pane the bounded inbound queue had to drop, which is what lets that queue bound memory without silently losing screen state. The reply lands on , which feeds the common self-resetting ANSI (visible grid *and* scrollback) through the drain, so everything on screen afterwards came out of that snapshot.

#### Replay reattach applies

A decoded `SessionReplay` reattach frame reproduces the session grid when written to a fresh terminal.

#### Replay decode failure

A `SessionReplay` with a corrupt zstd payload yields a `ReplayDecodeError` and leaves the terminal untouched and still usable, so the pane surfaces an error without crashing the reader.

#### Snapshot replay replaces prior state

The common replay encoder clears prior pane state before painting, so a tooling `ScreenSnapshot` replaces rather than appends onto the terminal without client-only reset wrapping.

#### Zero-dimension replay rejected

A replay reporting zero rows or columns is rejected up front rather than fed through the VTE pipeline.

#### Trim shifts marks

A `TrimScrollback` shifts surviving absolute marks down by the dropped-row count and drops marks anchored inside the trimmed region.

#### Trim clears input below delta

When the pending input-start row falls inside the trimmed region it is cleared, and a zero-row trim is a no-op.

#### Reconnect topology rebuild

`SessionList` rebuilds the session-to-workspace topology grouped by workspace in first-seen order, pruning workspaces without live sessions.

The registry's flat grouping is bookkeeping only; the window's actual regions and splits are no longer flattened on reconnect. The first list of a (re)connect carries the server-persisted `workspace_tree` (shipped back unchanged from `ReportWorkspaceTree`), which the reader parks — before it rebuilds the tab strip, so no frame sees the sessions without the tree — and [[crates/scribe-client/src/main.rs#TerminalView#adopt_server_topology]] adopts on the GPUI thread. For the first list of a connection, a live layout wins while this view is the parked tree's author: the view keeps a bounded history of its recent reports and ignores a reconnect echo found there only when every live workspace already has a local region. Missing regions force restoration even for a cached tree, covering a move committed just before disconnection. This exception does not apply to live workspace arrivals or tab re-files. A parked tree the view never reported means another client owned and reshaped the window since — a stale claim, the case where a leftover pre-update client once re-imposed its collapsed layout and closed every rebuilt workspace of the reconnecting window — and the view adopts the server's tree over its own layout. A fresh client start ([[crates/scribe-client/src/pane_shell.rs#PaneShell#is_unused]]) adopts unconditionally, and a cold-restart replay in flight still defers to the replay. On the frame an adoption rebuilt the regions, [[crates/scribe-client/src/main.rs#TerminalView#reconcile_panes]] skips its retain/close pass: the reader parks the tree before it rebuilds the tab strip, so that frame's strip can predate the adopted layout, and judging fresh regions against a stale strip would close on the server the very workspaces it just restored. [[crates/scribe-client/src/pane_shell.rs#PaneShell#adopt_server_tree]] prunes sessions missing from the list (collapsing half-dead splits, the same rule the cold path applies to panes without sessions), rebuilds regions, splits, and pane→session placement, and the view then attaches every visible pane, focuses the pane holding the tab strip's active session, and reports the pruned tree back so the server's copy matches what the window shows. Sessions in the list but absent from the tree stay ordinary tabs, exactly as before.

#### Server upgrade reconnect

The local IPC supervisor redials an upgraded server without restarting the GPUI process.

[[crates/scribe-client/src/main.rs#supervise_connection]] retains one window's IPC queues across a local server handoff, redials with bounded backoff, and sends `Hello` plus `ListSessions` before queued UI traffic. A successful connection resets the backoff from at most 2 s to 100 ms. [[crates/scribe-client/src/main.rs#local_step]] decides what follows from how the connection ended: it stops when the reader reports this window's acknowledged close, redials at once for a reclaim, and otherwise backs off. [[crates/scribe-client/src/main.rs#on_session_list]] rebuilds the registry, workspace metadata and tab strip, then reattaches retained panes. [[client#Remote Control#Reconnect State Machine|Remote desktops]] have a separate retry policy because a network interruption can change which machine answers.

#### Connection-scoped state

What a window holds only on one connection's word is forgotten in one place, [[crates/scribe-client/src/main.rs#begin_connection]], before every `Hello` on either transport.

[[crates/scribe-client/src/main.rs#ConnectionScoped]] is replaced whole there, so a field added to it cannot survive a redial. It holds the four capabilities that gate what this client sends ([[crates/scribe-client/src/main.rs#ConnectionCaps]]: Pi provider metadata, workspace tear-out, workspace move, tab transfer) and the agent-activity set. A request queued during an outage is written after the handshake, so a stale grant would send the next server a frame it never agreed to. The same function makes the sink wait for the new `Welcome` before input leaves, and retires the lost-control banner and the severance reason. The server repeats `WindowTakenOver` right after `Welcome` on every connection that lands on a window someone else holds, and a local claim that got a window is never told it was displaced, so a banner kept across a local redial froze a window that owned itself.

It also holds the config-fallback line a local `Welcome` carries while the server could not apply `config.toml` ([[protocol#Server Messages#Connection#Config fallback notice]]). [[crates/scribe-client/src/main.rs#on_welcome]] replaces it on every `Welcome`, so one without the line clears it, and `TerminalView::apply_config_reload` drops it when this window's own reload read the file ([[crates/scribe-client/src/config.rs#ConfigReloadPlan#file_rejected]] is false), since that reload also tells the server to re-read it. While set, [[crates/scribe-client/src/status_bar.rs#push_config_fallback_warning]] paints a warning glyph in the status bar's left group whose tooltip is the server's line, and the bar's status label says the restricted settings are in effect.

Three kinds of state are deliberately elsewhere. The other `Welcome` answers stay with their owners until the next `Welcome` replaces them: clipboard gating only admits inbound frames, and clearing the Beads capabilities would close open panels and discard the in-flight writes a reconnect reconciles. What a stream leaves behind when it ends (unsent input, in-flight transfers, correlated agent actions, unanswered prompts) is handled where the stream ends, because it must not run for a dial that produced no stream. The creates it took with it are marked here and settled by the first `SessionList` ([[client#GPUI Client Spike#Session Lifecycle#Creates lost with their connection]]). A remote desktop additionally retires clipboard jobs and consent prompts ([[client#Remote Control#Reconnect State Machine]]).

#### Frames from a newer server

The reader skips a frame whose message type this build has no name for, instead of ending the connection on it. Every other undecodable frame still ends the connection.

A window is a process that outlives a server upgrade. One frame the old build could not decode used to end [[crates/scribe-client/src/main.rs#run_reader]]; the supervisor redialled within 100 ms, the server replayed the same state, and when the frame was part of that state the window reconnected without end. The server has skipped undecodable frames since it was first hit by the same problem; [[crates/scribe-client/src/main.rs#next_server_message]] is the client's narrower version.

It is narrower because the reader pairs some replies with requests by arrival order and waits on others. Dropping a `SessionCreated` or a `SessionList` whose body failed to decode would leave the window connected but silently out of step, which is worse than a visible reconnect. So a frame is skipped only when all of these hold: it was read whole ([[protocol#Transport#Frame Format#Undecodable frames keep the stream aligned]]); the link is the local socket, since a remote link is exact-version and an undecodable frame there is a protocol fault; and its `type` names no message this build knows, which therefore cannot be the answer to anything this build asked. A known type with an unreadable body and a frame with no type end the connection as before. Each skip is counted in `UNDECODABLE_SERVER_FRAMES`; the first, and then each doubling of that total, is logged as a warning naming the type and telling the user to restart the window.

Nothing caps how many frames are skipped, by count or by rate. A skipped frame costs what an accepted one does: it was read whole under the same 64 MiB bound and the stream is aligned behind it. A stream of garbage is stopped by what it is: a junk length prefix is an oversized frame or a short read, and a junk payload is not a tagged message. What passes is a well-formed run of tagged messages this build has no name for, which is exactly a newer server's notices. An idle window receives no known frame between two of them, so an earlier cap of 64 in a row turned a periodic notice into a reconnect and full replay every 65 notices.

This only helps builds from now on, and only for message types added later. A known message whose shape changed still needs a capability bit or a writer-side shim such as [[crates/scribe-common/src/protocol.rs#LegacyLogin]]. `the_reader_skips_a_message_type_it_has_no_name_for`, `the_reader_still_ends_the_connection_on_a_frame_it_must_not_skip`, `an_idle_window_outlives_any_number_of_unknown_notices`, `a_stream_of_garbage_still_ends_the_connection` and `a_connection_outlives_a_message_from_a_newer_server` in [[crates/scribe-client/src/main.rs]] pin each clause; the last runs the production reader.

#### Created and exited transitions

`SessionCreated` registers a pane in arrival order without duplicating re-announcements, and `SessionExited` retires it and reports whether it was tracked.

An exit that drains a workspace also drops that workspace from the first-seen order, so a long-lived client that opens and closes many workspaces does not grow the order without bound; a session re-created in that workspace lands at the end, not at the old slot.

#### Create answers are matched by launch id

A `SessionCreated` or `Error` that names a launch id is paired with the `CreateSession` that carried it, so one refused or unanswered create cannot shift every later pairing.

Three queues hang off a create and all three used to be matched by arrival order alone: the sink's unanswered requests (tab or pane, the agent `ActionCompletion`, the typed launch origin), `RestoreRuntime.requested` (the launch binding a cold restart relaunches from) and the shell's pending panes. A refused create popped none of them, so every later answer took its predecessor's entry until the client restarted: a split became a strip tab, an agent action completed with someone else's session, a pane was bound to another launch. The server now echoes the request's launch id ([[protocol#Server Messages#Session Events#Create answers name their request]]) and each queue is keyed by it. Where the server names nothing, the reader claims the oldest request and records the session under that request's launch. So arrival order is used in one place, the reader, and the view only ever pairs by launch id.

On the reader, [[crates/scribe-client/src/main.rs#open_created_tab]] claims a named answer's own request wherever it sits, even when a `SessionList` put the session in the strip first, and records the id in the shared chrome metadata. [[crates/scribe-client/src/main.rs#on_server_error]] hands a named refusal to [[crates/scribe-client/src/main.rs#fail_refused_create]], which removes exactly that request, reports its `ActionCompletion` as `Failed` at once rather than leaving the server's one-minute timeout to do it, and leaves the origin latch alone because nothing about arrival order became uncertain. Every server error, a refused create included, is parked by [[crates/scribe-client/src/main.rs#park_server_error]] as one sanitized, bounded line and raised as a toast by the lifecycle tick, since a pane that closes or input that is discarded does not say why. One that names no create latches the origin fallback only on a connection that has named no answer, where it may be a refusal. A request the server drops without a word stays behind as an inert leftover until the connection ends. The next connection starts with the latch lifted, because its first list settles every such leftover before any create answer can arrive ([[client#GPUI Client Spike#Session Lifecycle#Creates lost with their connection]]).

On the GPUI thread, [[crates/scribe-client/src/main.rs#take_requested_binding]] gives a session the binding queued under the launch id recorded for it and nothing when this window queued none, so a reattached session can no longer take a pending create's binding either. [[crates/scribe-client/src/main.rs#TerminalView#retire_refused_bindings]] drains [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#take_refused_creates]] at the top of the reconcile pass and ahead of the binding sync, drops each refused request's binding and hands the refusal to the shell. A create the local queue refuses takes its binding back the same way.

The panes are paired by name too. Every queued pane is named by the launch it waits on: a split's, a workspace split's seed, and every pane of a cold-restart replay, whose restored tab roots are named as well ([[crates/scribe-client/src/pane_shell.rs#PaneShell#adopt_restored]]). Before each reconcile pass pairs anything, [[crates/scribe-client/src/main.rs#TerminalView#report_session_launches]] tells the shell which launch each session in the strip it has just read answers. [[crates/scribe-client/src/pane_shell.rs#PaneShell#take_pending_for]] then gives a session the pane queued under its launch and none when no pane waits on it, so a new tab arriving while a split is pending no longer lands in the split's pane; [[crates/scribe-client/src/pane_shell.rs#PaneShell#take_restored_root]] does the same for a restored tab's tree. It also tells a session nobody here asked for from one whose pane has left the layout, which becomes a tab ([[client#GPUI Client Spike#Pane Session Reconciliation#Answers are placed first]]). A session that ends before it was placed retires its launch like a refusal ([[crates/scribe-client/src/ipc_bridge.rs#IpcSink#retire_launch]]), so its pane does not wait for good. After a redial the end shows only in the list, which then no longer has it.

[[crates/scribe-client/src/main.rs#TerminalView#retire_refused_panes]] retires what a refused launch had queued, inside the reconcile pass after parked workspace metadata is applied and before any pairing ([[crates/scribe-client/src/pane_shell.rs#PaneShell#retire_refused_launch]]). It is a layout change and not a focus move, so it leaves the strip's selection and the reader's intent alone: selecting the old tab here used to hide a tab created after the refused split. The pane always stops waiting. Beside other panes in its tab it is closed, as closing it by hand would. If it was a restored tab's root, the tab is left orphaned and the first surviving pane's session to be adopted takes it over and is promoted to a strip tab. [[crates/scribe-client/src/pane_shell.rs#PaneShell#close_focused_pane]] leaves the tab orphaned at once when the user closes the root's pane before its answer, because by the time the create is retired the pane no longer leads to its tab. A restored tab with no other pane is dropped, and a region left without any tab collapses as it does when its last session exits. A workspace split's seed takes the region it was to seed with it and closes the workspace on the server; the workspace is always asked for before the seed, so its answer has re-keyed the region by then. Retiring only the split case, as this first did, left the sink, the pane queue and the tab-root queue disagreeing after a refusal during a replay: a later tab's session was placed inside the refused split's tab, or a surviving split was left in a tree no strip tab reached.

Arrival order remains the reader's rule wherever nothing is named: an older server, every remote window (the server clears a peer's launch id, so nothing is echoed), and a request that carried no id. There a refusal still latches the origin fallback and the next answer still claims the oldest request, exactly as before. The echo of an attach is told apart by the session: this window already lists it, also when its pane was closed meanwhile.

"Nothing is named" is a fact about the connection, not about one frame. A naming server also sends frames without a launch id that are not this window's answers: the acknowledgement of an attach, a session a peer made in a shared window (its id is cleared), a session moved in from another window (its id is hidden until the envelope is rebound). Treating each of those as "an older server" let it take the oldest request, binding or pane, after which the real named answer found nothing: a split became a tab, and two sessions shared one launch id so that a cold restart relaunched the owner's command in the peer's pane. So the first create answer or refusal that names its request latches `ConnectionScoped::names_answers`, and from then on [[crates/scribe-client/src/main.rs#open_created_tab]] claims no request for an unnamed frame on that connection. The latch lives with the other connection-scoped state and is cleared by [[crates/scribe-client/src/main.rs#begin_connection]], because the next connection may be to an older server. Until a connection's first named answer, arrival order still applies; that gap is what a `Welcome` bit would close. One pairing is still positional even against a naming server: `CreateWorkspace` to `WorkspaceInfo`. A pane whose request was dropped without a word is no longer in anyone's way, but it stays queued until the next connection's first list, and until then a replay with such a pane does not report itself finished. See [[test#GPUI IPC Bridge#Named create answers take their own request]] and [[test#GPUI IPC Bridge#A refused create retires what it queued]].

#### Creates lost with their connection

A create written on a connection that has ended is settled by the first `SessionList` of the next one: named there, it was answered; otherwise it is retired as if refused by name.

A create can go unanswered because its stream died, or because this window had been displaced and the server ignores a displaced client's frames. Its pane used to stay as an empty split that nothing would ever fill. [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#mark_earlier_creates]] runs in [[crates/scribe-client/src/main.rs#begin_connection]] and marks every unanswered create whose frame is no longer in the outbound queue. One still queued was never sent, is delivered on the new stream and stays unmarked. [[crates/scribe-client/src/main.rs#settle_earlier_creates]] then goes through the marked ones on the first list. A launch no session carries takes the refusal path, so its pane, binding and agent action are all retired.

A launch the list names was started and only its acknowledgement was lost. The list cannot tell a pane from a tab, so the strip has the session as a tab; [[crates/scribe-client/src/main.rs#TerminalView#fill_queued_pane]] files it as a pane again when it belongs to a split, puts it in the pane that waits for it and attaches it to the new connection.

An older server and a remote host name no launches, so there every marked create is retired and a session that was started after all stays the ordinary tab the list makes of it. A remote link's end clears the whole outbound queue, so all of its creates are marked. That replaces an earlier special case that adopted the server's tree over a remote layout with a waiting pane.

#### Creates cancelled by closing their pane

Closing a pane that still waits for its create, or a tab around one, cancels that create by launch id. The session whose answer names it is closed and gets no pane and no tab.

The user's decision is recorded on the unanswered request by [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#cancel_create]], and an agent action waiting on it fails at once. Nothing is inferred from a pane session that has no waiting pane, because closing a session nobody asked to close destroys work. [[crates/scribe-client/src/main.rs#TerminalView#cancel_creates]] serves every close path: the pane, the tab, and the close button of a lower region's tab when that session is the tab's only one. A region still waiting for its own seed has no tab, so neither close command acts on it.

[[crates/scribe-client/src/main.rs#close_cancelled_create]] acts on the record when a `SessionCreated`, or the first `SessionList` of a later connection, names the launch. [[crates/scribe-client/src/main.rs#withhold_cancelled_sessions]] keeps such a session out of any list before it is filed. A create still queued is sent and settled the same way. The record goes with the request: when it is answered, refused or settled as lost. An answer the reader took just before the pane was closed is found by its launch and closed by the view, but only when the server named that launch ([[crates/scribe-client/src/chrome_metadata.rs#ChromeMetadata#session_for_launch]]). One paired by arrival order may answer a later request, because a refusal that named nothing leaves its request first in line, so that session becomes a tab instead.

An answer that names no launch, from an older server or a remote host, claims the request as if it had not been cancelled. Its session is left running, as a tab in the background.

#### Takeover adoption

A takeover `Hello`'s `Welcome` records the adopted window id on the registry.

### Prompt Marks And Jumps

The running client ingests the server's OSC 133 `PromptMark` stream into per-session command records and navigates them with `prompt_jump_up`, `prompt_jump_down`, and `jump_to_failure`.

Before this all five surfaces were dead: the marks were dropped by the reader's catch-all and the three chords were swallowed by the key path.

 holds the records — the port of the legacy client's per-`Pane` `command_records` — as absolute scrollback rows plus a . The record type itself is , owned by the scrollbar module because the store and the overlay's ticks are two ends of one record rather than two types that have to be converted between. `A` opens a record at the prompt row and prunes anchors the grid no longer holds, `D` resolves the most-recent still-open record from its exit code (`None` stays `Unknown`, so an unreported exit is never a failure), and `B` / `C` only move the pending input start.

The marks are anchored by the drain, not the reader, because an absolute row only means anything once the output that moved the cursor has been applied. `PromptMark`, legacy `ScrollBottom`, and `TrimScrollback` therefore travel the pane's own ordered channel as  variants and come back out of  as  entries interleaved with that pane's output runs;  then applies each in turn against the same grid. The server helps: it sends the `PtyOutput` chunk carrying the OSC before the `PromptMark` it parsed out of it, so the mark lands on the row the shell actually drew.

A `TrimScrollback` is applied there too, and it is two operations, not one.  first replicates the trim on the display grid — the server suppressed the AI session's ED 3, so the sequence never reached the client and the grid would otherwise keep rows the server has already forgotten — and reports how many of *its own* oldest rows that removed.  then shifts every surviving anchor by exactly that count through , retiring the marks whose rows are gone. The drop is measured on the client's ring rather than taken from the server's reported history, because the server names only the size it kept.

A row can also leave the top with no trim at all. Once the ring holds `terminal.scrollback_lines` rows, every new row evicts the oldest, and a rebuild can come back with fewer rows than the grid had. Either way each absolute row drops by one per row lost, and Alacritty reports neither. The display ring is therefore kept `EVICTION_HEADROOM` rows larger than the configured scrollback, and [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#settle_overflow]] trims it back after every parse step, which turns each eviction into a counted trim. [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#advance_output]] parses a frame in steps short enough that ordinary output cannot fill that headroom, so the count is exact for it at any burst size.

A synchronized update is the exception to stepping: the parser holds it back and replays all of it inside the step that ends it, or when it times out. [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#ring_limit_for_step]] widens the ring for that one step by the held byte count, up to `SYNC_REPLAY_HEADROOM` (2,048) rows, so a replay that scrolls up to 2,560 rows through a full ring is still counted exactly, which covers an agent's full re-render. A larger replay fills the ring and the marks are retired. The cap bounds what a program can make the client allocate: the extra rows exist only during that step, about 5 MB at 80 columns and 12 MB at 200. Alacritty's storage keeps at most 1,000 spare rows, so a replay that scrolls more than that frees its extra rows at the trim and allocates them again the next time. On the alternate screen the primary grid cannot be reached, so steps are kept to the bare headroom there and nothing is widened.

When the ring does fill inside one step, the count is unknown and is recorded as every row the grid holds, which retires the marks rather than leave them on the wrong rows. Two streams can still do that: a burst of multi-row scroll sequences, and a synchronized update that leaves the alternate screen and then scrolls more than the headroom. After every step the display offset and the vi cursor are also pulled back inside the history, because Alacritty clamps them to the larger ring.

The count is [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#evictions]], tagged with the grid that kept it. [[crates/scribe-client/src/session_lifecycle.rs#PromptMarks#settle_evictions]] subtracts the rows counted since a session's marks were last settled. Every reader settles first: the drain before it records a mark, a jump before it compares, and the scrollbar before it places ticks, against the count captured in the frame it paints. An explicit trim is not counted there; its caller still reports it through `on_trim`.

Three shifts stay unhandled. A resize re-wraps rows, so no row count carries across it. `clear` (ED 3) and a terminal reset empty the scrollback without a trim. A rebuild is only seen by its net change in size: a snapshot taken after the server's own full ring evicted rows this client never parsed (a reconnect after missed output) has the same size and different rows, and nothing on the client can tell how many, so marks recorded before it are off by the rows missed.

The IME composition anchor is an absolute row too. [[crates/scribe-client/src/preedit.rs#PreeditMachine#settle_evictions]] moves it and an in-flight composition by the same count on every paint.

All three jumps share , which resolves the focused session, compares the marks against , dissolves the split-scroll pin a landing would otherwise outlive, and moves the viewport with . `jump_to_failure` with no failed command is a deliberate no-op rather than a jump to the nearest thing (FR-011). A legacy `ScrollBottom` stays decodable but is ignored while the viewport is scrolled, preserving the viewed anchor and split-scroll state.

Verified against the running app in .

#### Mark state machine resolves exits

`A` opens a record, `D` resolves the most-recent open one from its exit code (`Some(0)` success, `Some(≠0)` failure, `None` unchanged), and a `D` arriving once every record is resolved rewrites nothing.

#### Marks settle against the grid's eviction count

A session's marks move down by the rows its grid evicted since they were last settled, exactly once per row.

A settle with no marks creates no store, the first count only sets the baseline, an older count from a frame the drain has moved past is ignored, a new mark settles the old ones first, and a count from a replaced grid resets the baseline instead of shifting.

#### A rebuild that drops rows moves the marks

A mark recorded under twelve rows of history is found eight rows lower once a rebuild leaves four, and a rebuild that drops nothing leaves it where it was.

#### Jump picks the neighbouring mark

`jump_target` takes the newest mark strictly above the viewport top going up and the oldest strictly below it going down, so repeated presses walk the list one command at a time and an unknown session has nothing to jump to.

#### Failure jump picks the newest failure

`failure_target` reverse-scans for the most recent `Failure`, skipping successes and unresolved records; a trim re-anchors the survivor and an exited session forgets it.

#### Evicted anchors are pruned

A new `PromptStart` drops records anchored past `history + screen_lines`, so marks whose rows the grid no longer holds cannot be jumped to.

### Tab Strip And Key Dispatch

The shell's live key path runs the configured bindings before the PTY encoder, so tab shortcuts open, switch, and close real server sessions instead of leaking their chord as terminal bytes.

 lowers each `KeyDownEvent` through  and , and is consulted after the overlays own the keyboard but before , which runs the ported byte encoder for everything no binding claimed — an unbound named key such as PageUp/PageDown therefore reaches the PTY as `CSI 5~` / `CSI 6~` instead of being dropped. The resolved  is handed to , the shell's single live dispatch point, which the command palette also targets so a row and its chord can never drift apart. A matched  reaches ; the four scrollback actions and the three zoom actions run () and the three mark-relative jumps run (), and the clipboard pair copies the pane selection and pastes the host clipboard back through the spec-011 gate () — so no bound shortcut is swallowed any more. That dispatcher still matches exhaustively rather than with a `_` arm, so a new `LayoutAction` fails to compile instead of joining a dropped set unnoticed.  ratchets that set.

The tab actions drive the IPC sink: `new_tab` and the four AI-tab shortcuts send  into the focused workspace (the AI variants through , which the server turns into a plain-tab shell that runs the CLI in command position and exits with its status), `next_tab` / `prev_tab` / `select_tab_N` move the selection and re-, and `close_tab` sends . Every tab shortcut names the region the user is in — the shell's, not the strip's — and [[crates/scribe-client/src/tab_session.rs#TabSessions#select]] counts only that region's tabs, so a digit cannot reach a neighbouring region's. The same switch/close paths are what the titlebar's tab buttons emit, resolved from a row position to a tab through [[crates/scribe-client/src/main.rs#TerminalView#titlebar_slot]], so pointer activation and keyboard shortcuts stay in lockstep instead of maintaining a second tab-only code path.

#### Launch-only suspend protection

Bare Ctrl+Z is silently suppressed only for the focused session proven to have been launched or replayed as AI by Scribe. Plain, custom, manually observed AI and unknown old-origin sessions stay native.

[[crates/scribe-client/src/main.rs#TerminalView#on_key_down]] checks Control with no Alt, Shift, platform or function modifiers after configured bindings and all existing keyboard owners, including share control. It uses only the focused session and a fixed map lookup before encoding or terminal effects. The swallowed press is never recorded as sent, so [[crates/scribe-client/src/main.rs#TerminalView#on_key_up]] drops the paired Z release even after focus or modifiers change, by the same rule that pairs every release with its press. Paste and automation byte paths are unchanged.

[[crates/scribe-client/src/main.rs#open_created_tab]] records optional `ai_launch_origin` before adoption. [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#enqueue_create_session]] captures actual typed intent in the existing FIFO before enqueue and rolls it back on local enqueue refusal. Known attach echoes cannot claim it. A server Error that names no request, or the end of a served connection, permanently invalidates pending-origin fallback for answers claimed by arrival order on that shared sink. Neither reconnect nor draining the FIFO proves alignment again. Their delivery and pane/tab completions remain unchanged; only a new sink starts with trusted fallback. An answer or refusal that names its request is exact, so it neither sets the latch nor is affected by it; see [[client#GPUI Client Spike#Session Lifecycle#Create answers are matched by launch id]]. Every [[crates/scribe-client/src/main.rs#on_session_list]] reconciles origins independently of first-list chrome seeding: server true/false wins, absence retains independently proven intent for the same live session, and inventory removal or SessionExited forgets it. Hooks, disabled visual integrations and mutable restore bindings never establish or clear origin.

Old peers can lose metadata across downgrade. A fresh client cannot protect unknown-origin sessions; retained authoritative client intent is the only absent-field fallback. Cold replay derives origin from its actual outgoing launch, without a disk schema change. See [[test#Visual E2E Tests#Tab and window chords reach their actions#Launch-only Ctrl+Z routing and lifecycle]].

#### A tool tab binds to its tool

`new_pi_tab` is Pi's launch-only AI shortcut; capability negotiation chooses its wire representation without changing its working-directory policy.

[[crates/scribe-client/src/main.rs#TerminalView#create_pi_tab|create_pi_tab]] applies the shared project-root-default AI CWD, then sends a fresh `AiLaunchSpec { provider: Pi }` when the server advertised Pi support. Otherwise [[crates/scribe-common/src/protocol.rs#pi_launch_metadata]] returns the legacy `ShellTool::Pi` shape and [[crates/scribe-client/src/main.rs#TerminalView#create_shell_tool_tab|create_shell_tool_tab]] uses the same CWD. In both cases the server owns a zero-argument `pi` command in shell command position, followed by shell-specific exit-status preservation. See [[test#Test Harness#Pi Provider Compatibility#End-to-end Pi recipes]].

Each connection advertises `Hello.pi_provider = true`, resets its cached server capability before reconnect, and latches `Welcome.pi_provider`. Once Pi state arrives, the ordinary AI tracker renders it and AI metadata outranks retained shell-tool identity; an older server or downgraded session list still reconstructs `ShellTool::Pi`. Pi has no resume shortcut, but a state edge that names its session file promotes the binding to a targeted resume like any other provider's.

It also advertises `Hello.ai_background_wait = true`, so the server sends `WaitingForBackground` rather than its `Processing` downgrade.

Each connection likewise advertises `Hello.workspace_transfer = true`, clears its cached server bit before reconnect, and latches `Welcome.workspace_transfer`. Future tear-out UI must remain disabled until that bit is true, so an old server cannot receive a transfer request it cannot handle.

Warm reconstruction retains the best typed identity available; see [[client#Client#GPUI Client Spike#Hot Restart Reattach#Retained shell-tool bindings stay structured]].

`new_window` opens a second top-level window in the same process through , rather than re-spawning the binary the way the winit client's `spawn_client_process` had to — GPUI is multi-window, as the settings window already shows.  builds each window's own `Shared` state and its own IPC connection, and `main` calls it for the startup window too, so the two paths cannot drift. Independent state is what makes it a window rather than a mirror: the `Hello` on that second connection carries no window id, so the server registers a *new* window and gives it its own sessions, tab strip, and status line.

 is the ordered strip both sides share behind a mutex.  rebuilds it from `SessionList`, appends focused tabs on `SessionCreated`, and drops them on `SessionExited`;  mirrors it into the titlebar on redraw.

A tab preserves four independent sources: shell basename, OSC 0/2 window title, OSC 0/1 icon title, and AI task label. `TitleChanged` and `IconTitleChanged` update only their own native source; provider notices update only AI metadata.  resolves icon title, window title, AI label, then shell. Blank OSC 1 reveals the latest window title; blank OSC 0 clears both native sources because that sequence emits both reset events. `SessionList` and handoff preserve every source unchanged, so reconnect order cannot change ownership. Verified against the running app in . Because the server re-announces `SessionCreated` as its acknowledgement of every `AttachSessions`, only a genuine insert by  triggers an attach — treating the echo as a new tab would attach in an unbounded loop.  then posts that session as the reader's attach intent on the shared [[crates/scribe-client/src/session_focus.rs#SessionFocus]], and the reader reads that store's current session on every message so it sees both its own earlier attach and a switch made on the GPUI thread. A genuine insert that answers this window's own `CreateSession` is adopted rather than attached; see [[client#Client#GPUI Client Spike#Session Lifecycle]].

### GPUI Terminal Viewport Wiring

The running client reaches the ported viewport modules — scrollback navigation, vi / copy mode, split-scroll, smart selection, and font zoom — through , the one type that owns a live `Term`.

A split window holds one of those per pane, so every surface below acts on the focused pane, reached through .

Before this,  read the *screen* rows and ignored the grid's display offset, so the pure modules were untestable in the product: no scroll could change a pixel. It now reads the viewport through the offset, which is what makes `scroll_up` / `scroll_down` / `scroll_top` / `scroll_bottom` real.  runs each of the four  variants through , and [[crates/scribe-client/src/main.rs#TerminalView#snap_to_bottom_for_input]] ports the winit rule that typing into a scrolled pane jumps back to the live bottom. [[crates/scribe-client/src/main.rs#input_submits]] treats Pi's unmodified Kitty Enter exactly like legacy CR, while Shift+Enter remains a continuation.

Split-scroll is decided across the shell/terminal boundary because each side owns half the inputs. The shell contributes the pair — the `scroll_pin` config key and whether the focused session runs an enabled AI provider — on every frame through ; the terminal adds the live half (scrolled up, normal screen) in  and sizes the pin with  and . Rather than the winit client's dual render, the split is expressed in the snapshot itself: the trailing `Content::pin_rows` rows are read from the live screen anchored on the shell cursor while the rows above stay at the scrolled offset, which is the same cursor-anchored translation  describes in pixels, done in row space where a cell grid can express it exactly. Which grid line each row shows is held once, in [[crates/scribe-client/src/viewport.rs#ViewportMap]]: the snapshot build, the click-to-cell lookup, the selection projection, the find highlights and the IME placement all read it, so a highlight lands on the row whose text it names in both halves of the split. [[crates/scribe-client/src/terminal_element.rs#TerminalElement#paint_split_scroll]] draws only the seam. [[crates/scribe-client/src/terminal_element.rs#TerminalElement#paint_jump_button]] uses the same geometry for every scrolled pane, placing a 30px control above the divider when pinned and in the pane's bottom-right otherwise. Typing keeps the pin up; Enter collapses it, exactly as the winit client behaves.

Vi mode is a shell-owned keyboard mode, so it enters through the  table (`ctrl+shift+space`) rather than a `KeybindingsConfig` field it has none of — which also means it yields to a user rebind that lands on the same keys. While it is active,  sits between the shell chords and the configured bindings: a bound chord still runs (paging the scrollback keeps working), a bare motion key drives  through , and every other bare key is swallowed so `j` can never leak into the shell. The cursor is published on the snapshot in viewport coordinates and outlined by  as a hollow box, so the character under it stays readable.

Smart selection reaches the product through the right-click menu.  lowers the pointer position onto a grid cell using the bounds the grid canvas recorded for the frame,  resolves that cell against the display offset before matching, and  lowers each resolved action onto the  that runs it — one-for-one with the winit `smart_selection_context_action`, so a rule authored against the legacy client behaves identically.

Zoom folds  into the grid font rather than into the config:  is the single place both a zoom step and a config font reload rebuild  from `appearance.font_size` plus the live zoom level, so a saved font-size edit rebases the zoom instead of discarding it, and both paths republish cell metrics to the server through .

A zoom step therefore re-lays the grid, not just the glyphs: the pane geometry is divided out of the window's measured grid area (), so a smaller font buys real columns and rows and the `Resize` that follows carries them to the server, which is what makes the freed pixels part of the terminal instead of dead space.

The level is not runtime-only state: it is persisted with the window's geometry record and restored with it — see [[client#Client#Window State]] for what is stored and why it is the level rather than a font size. A step needs no write path of its own, because the rebuild's `cx.notify()` brings the new level through the per-frame [[crates/scribe-client/src/main.rs#TerminalView#capture_geometry]], where it arms the same debounce a move or a resize does.

Covered headlessly by  and against the running app by  and .

### GPUI Mouse Wheel And Reporting

The grid band carries the pointer surfaces the running client had none of: a scroll-wheel listener, and the xterm mouse reporter every button gesture now asks before claiming the click for itself.

The crate previously contained no wheel handling of any kind, and `mouse_reporting.rs` shipped with a green golden-byte suite and zero live callers — the two losses  now closes.  is the wheel's single entry point: it converts the event to rows, asks  who claims them, and then either encodes a button 64 / 65 report, sends the mode-1007 cursor keys, or moves the viewport through the same  the paging chords use.

The button paths are a chain of first-refusal. ,  and  each return whether the application claimed the event; only when they decline does the click mean selection, primary-selection paste, or the context menu. Middle and right releases exist purely for the reporter — they carry no client-side gesture, but a mode-1002 drag needs its button-up.

The held button and the last reported cell live on `PointerState` beside the selection classifier rather than inside it, mirroring the winit split between `mouse_selecting` and `mouse_report_button`. A physical button-up always drops the tracked button, even when the release itself cannot be forwarded (tracking turned off mid-drag, or Shift held now), so the next pointer move cannot report a phantom drag.

Reports go out through , deliberately *not* the keystroke path: a mouse report must neither snap a scrolled viewport back to the live bottom nor dismiss an AI attention state, and a live share viewer sends nothing at all. Each forwarded payload is logged with its control bytes escaped, which is what lets a scripted run assert the exact sequence.

Covered headlessly by  and against the running app by .

### GPUI Command-Mark Scrollbar

Each pane paints a non-reserving overlay scrollbar on its right edge, ticked with the command boundaries the OSC 133 stream reported: theme green for a success, red for a failure, neutral for an unresolved exit.

`scrollbar.rs` was ported byte-for-byte from the winit client and then referenced by nothing at all — the running client painted no scrollbar. What was missing was every connection to live state, and each one lands somewhere different.

State lives on the view, not on the element.  keys a  per *session* rather than per pane, because the fade belongs to the scrollback being scrolled: moving a session between panes carries its thumb with it, and a pane with no session has nothing to scroll.  drops a closed tab's state alongside its grid.

Geometry is resolved during paint, because only the grid canvas knows the pane's pixel rect and the whole point of the overlay is that it hugs the right edge of the cells instead of reserving a gutter the layout would subtract.  therefore supplies the *data* —  read live off the grid by , the pane's marks cloned out of the shared prompt-mark store, and the theme palette — and  calls  against the real bounds and lowers the result onto rounded GPUI quads. Whole-pane rebuilds trim the ANSI replay's synthetic history back to the server's authoritative `scrollback_rows`, so a fresh pane stays at zero history and wheel input cannot expose a blank scrollbar. The track spans the full canvas with no tab-bar inset, because this client's tab strip lives in the window titlebar.

The palette comes from the theme, never from config.  takes the derived `chrome.scrollbar` slot (whose 40 % alpha doubles as the resting fade ceiling) and the ANSI green/red for the ticks; `appearance.scrollbar_width` and `appearance.scrollbar_color` stay deliberately unread, because both are declared removed keys for the GPUI client and the width is fixed at .

The fade is wall-clock. [[crates/scribe-client/src/scrollbar.rs#ScrollbarState#redraw_delay]] schedules the idle-delay boundary, then frame-paced opacity/width changes, including the final clearing frame. Stationary hover and drag schedule no fade frames. Only placed panes participate. Reduced motion snaps width and hides the thumb at expiry without an interpolated ramp; paging and pointer paths still reveal it.

The pointer surfaces reuse the module's own hit-testing.  offers a left press to the scrollbar before the mouse reporter, mirroring the winit client's chrome-first ordering: a click on the thumb was never meant for the application below it. A press on the thumb starts a drag, a press elsewhere in the 3x hit zone jumps the viewport to that point on the track, and both land on  so they share the split-scroll bookkeeping the keyboard path does. Hover is tracked even while an application owns the pointer, because the hover widen is what makes the 6 px thumb grabbable at all.

Covered headlessly by  and against the running app by .

### Share And Control Handoff

What this window shows about the other devices using it: the roster of a shared window, the phones connected to the machine, and the hint and prompt for a phone that controls or asks to control a session.

[[crates/scribe-client/src/share.rs#ShareChrome]] is the shared aggregate: the mirrored roster, the connected devices, the sessions phones control, the pending request and the transient hint, plus this connection's own seat from `Welcome`. The reader folds `ShareRoster`, `ShareEnded` and the session-control inventory into it, repainting on every change; a roster that drains back to a single participant tears the roster surfaces down. There are two sharing modes and neither has window-level turn taking: in a shared window everyone types, so the roster names no holder, and under take control another desktop displaces this window outright ([[client#Remote Control#Displaced and Lost Control]]).

A phone's pending request for control is a full-window modal, so it is answered before any binding, overlay or PTY byte; every other key reaches [[crates/scribe-client/src/share.rs#ShareChrome#intercept_session_key]] after the configured bindings. A key in a session a phone controls raises the hint naming the phone and is dropped, Enter while that hint is up takes the session back, and the prompt's Enter or Esc grants or denies. Each decision leaves through the sink as `ReclaimSession` or `SessionControlDecision`. A guest in a shared window ([[crates/scribe-client/src/share.rs#ShareChrome#is_guest]]) can create tabs and panes directly, so the requesting desktop gets the session and can place it in the intended split. Palette actions to close panes or tabs or open a separate host window still go to the owner as `DispatchAction`.

Rendering has two halves. [[crates/scribe-client/src/share.rs#share_overlay]] draws the roster panel, the hint strip and the dimmed modal on the window's overlay layer, and the status bar carries the share badge and the device span. A hint contributes its exact expiry deadline to [[crates/scribe-client/src/main.rs#TerminalView#redraw_deadline]], so a notice also clears when terminal traffic has stopped.

The surface is verified against the running app by `tests/e2e/visual/share-control.sh`, not headlessly.

### Project groups in one region

Local tabs group by the full project path of each tab's root session. A group is a run of tabs within one region, so changing directory neither creates a split nor transfers session ownership.

[[crates/scribe-client/src/project_tabs.rs#TerminalView#sync_projects]] classifies CWD reports, restored inventories and settings changes using [[common#Configuration#Workspaces]]. A split child cannot move the whole tab. [[crates/scribe-client/src/tab_session.rs#TabSessions#group_projects]] preserves surviving group order, appends arrivals after existing members and restores selection by session ID. It leaves the launch FIFO alone. Classification and the rendered inventory use the same strip snapshot. Reclassification waits for replay and tab or group drags to finish. A changed order goes through the normal deduplicated tree report. Groups need no new tree field or disk format. Remote windows retain the server's region name rather than interpreting remote paths against local roots.

[[crates/scribe-client/src/project_tabs.rs#TerminalView#decorate_projects]] gives the titlebar and lower bars the same labels and frames. Equal basenames show distinguishing parent components. Colors start with the configured name hash and use a free palette color on collision. Unmatched tabs share a muted Ungrouped run beside named groups. With no named groups, a single region stays label-free and multiple regions keep their neutral labels. A group label recalls its last shown tab, falling back to its first tab. Individual tab drags stop at each project boundary.

Drag a label along its own strip to reorder the group, including Ungrouped. [[crates/scribe-client/src/project_tabs.rs#TerminalView#project_drop]] uses painted tab edges on both top and lower strips. The insertion marker falls before a group to the left or after one to the right. Holding the label at a scrollable edge reveals hidden targets. **Move tab group left** and **Move tab group right** in the command palette swap the focused group with an adjacent one, rechecking both sessions on confirmation. [[crates/scribe-client/src/tab_session.rs#TabSessions#move_group]] preserves the order within each group and the shown session. Escape, a drop on the source, or a change in strip membership or order cancels the move. A successful drop reports the new tab order through the existing tree. Outside the source strip, the label still drags the entire physical region.

Keyboard focus follows session identity across regrouping, including the close button. Within the strip, Ctrl+Shift+Left or Right on a focused tab respects the same project boundary as dragging. A small pointer movement during a label press still recalls the group when GPUI suppresses the click. Escape or focus loss rolls back live tab swaps. Returning to the source bar and releasing keeps the visible order. [[crates/scribe-client/src/project_tabs.rs#TerminalView#project_insertion_index]] places a cross-region drop gap inside the matching run or on a boundary if the project is new. The transfer uses that same index.

Framed tabs shrink to 112 pixels, unframed tabs to 56. The strip then scrolls horizontally. Selection reveals its tab without snapping back during manual scrolling. [[crates/scribe-client/src/painted_tabs.rs#PaintedTabs#strip_scroll]] waits for GPUI to measure a new or resized viewport before revealing the selection. A first-tab change can create a new viewport even when the window size stays fixed. Digit shortcuts, previous/next and the command palette use the grouped order. Local **Open workspace folder in new tab…** opens the directory picker. **Switch to** rows find individual tabs by title, workspace and path, targeting session IDs. Pane accents, CI and Beads follow the selected tab; a pending switch hides stale project controls. AI launches resolve the focused pane's own project.

A topology rebuild retains the previous acknowledged root of each surviving region until inventory arrives. A root change retires board state, editors and queued writes before the next project can use the same issue IDs; a write lost that way is reported by a [[client#Beads Board CLI Data Source#Guarded issue writes#Notice toasts|toast]]. A tab whose directory has not been reported yet names no project, so opening one leaves the region's board, panel and CI strip in place until the report arrives. The desktop includes the displayed root in [[protocol#Client Messages#Beads issue writes]] as a precondition. A reply naming a retired root reports its outcome in the status bar without completing a different project's editor or card drop.

The GPUI regression covers interleaved same-name projects and unmatched tabs, switching a live tab between projects and out of all roots, tab order, focus, launch directory and FIFO preservation.

### Tab Order And The Reported Tree

A window's tab order, which tab is active, and where the window sits on the desktop are all *reported* state: the client owns them, and anything it leaves out of its report is state the user loses on the next restart.

[[crates/scribe-common/src/protocol/tree.rs#WorkspaceTreeNode]]'s `Leaf` has carried the whole shape from the start — `session_ids` ("Ordered session IDs for tabs in this workspace"), `pane_trees` parallel to it, and `active_tab_index` — and the server persists the per-window tree and re-applies the order through `apply_tab_order_from_tree`. The GPUI shell filled in only the session its visible pane was showing and hardcoded `active_tab_index: 0`, so the server was told a one-element order and never learned which tab was active. [[crates/scribe-client/src/pane_shell.rs#region_tab_payload]] now builds the leaf from the window's strip: every tab of the region in strip order, the live split at the active tab's index (a lone pane needs no tree — the `display_tree` of a [[crates/scribe-common/src/workspace_tree.rs#WireTab]] rebuilds it from the tab's own id), and the index of the tab in the region's focused pane. A pane whose session the strip has not caught up with is appended rather than dropped.

The strip stops being derived from the server. [[crates/scribe-client/src/tab_session.rs#TabSessions#reconcile]] folds a `SessionList` in without reordering: the list says which sessions exist, never what order the user put them in. Replacing the strip wholesale undid every drag-reorder on the next list, and because the server grouped its answer by a `HashMap` of workspaces it also reshuffled a multi-region window on every reconnect. Order is restored from the tree instead — [[crates/scribe-client/src/pane_shell.rs#wire_tree_tab_order]] flattens every region's tabs left to right and the adoption orders the strip by it, then activates the tab the shell's focused pane is showing. When the attached session is missing from a list, the window attaches the tab that session's own region now shows, and only falls back to the first region's when that region is gone, so a redial after the focused session died does not move the keyboard to another region.

Because the order and the active tab are only durable once reported, a tab switch and a drag-reorder now report too, alongside the existing split/close/adopt triggers. The report is deduplicated against the last one, so a switch that changes nothing costs one tree build and no traffic.

A drag may also cross the titlebar/lower-bar boundary. [[crates/scribe-client/src/main.rs#TerminalView#update_tab_subtree_drag]] resolves the other region's bar and insertion slot while the existing titlebar or lower-bar marker remains the native GPUI drag. A release back over the source bar keeps the visible swaps if no other target is active. Escape and window blur undo swaps even if the pointer never left the bar. [[crates/scribe-client/src/main.rs#TerminalView#rollback_tab_subtree_reorder]] finds the session by ID and restores its original slot only if it still belongs to that region.

A release over another region restores the provisional source order before sending one capability-gated `MoveWorkspace` with `WorkspaceMoveOperation::MoveTab`. The client waits for the server's `SessionList` and tree before changing region membership.

[[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#sessions_for_window]] answers in the same order for the no-tree fallback: the window's own reported tree leads, and anything it does not name follows in workspace-stored order with the workspaces in a stable id order.

### Restored Window Placement

A restored window is moved back onto its monitor after it is mapped, because the bounds `open_window` is given are only a hint.

GPUI's X11 backend passes the requested origin to `create_window` but sets no `USPosition`/`PPosition` size hint, and under ICCCM 4.1.2.3 a window without one is placed entirely at the window manager's discretion — Mutter takes it and puts every window on the active monitor, which is why restored windows all came back on one screen however good their geometry record was. This is a known, unfixed upstream gap rather than a stale pin or a missed API: `PlatformWindow` exposes no position setter at all, and the gap is the root cause behind open Zed issues 8345, 41246, 12521, 47231, and 40666. No upstream PR proposes setting `size_hints.position`, so Scribe works around it entirely on its own side instead of forking gpui: GPUI exposes `Window::resize` and no way to move a window, so [[crates/scribe-client/src/monitor.rs#apply_saved_position]] issues the move over the same X11 connection this module already keeps for `RandR`.

The move goes out as an EWMH `_NET_MOVERESIZE_WINDOW` client message with `StaticGravity`, sent to the root window with `SubstructureRedirect|SubstructureNotify` so the window manager rather than the X server answers it. A plain `ConfigureRequest` carries the window's default `NorthWestGravity`, under which the coordinates name the *frame's* outer corner while the record holds the content origin — so a restore landed one border and one titlebar down and right of the record, and repeated it on every restart until the window walked off the screen. EWMH 4.2 exists for exactly this: `StaticGravity` makes the coordinates the content origin whatever decoration the window manager drew, so the round trip is exact and there is no residual to measure. Window managers that do not advertise `_NET_MOVERESIZE_WINDOW` in `_NET_SUPPORTED` fall back to the `ConfigureRequest`.

The message restates the window's current size even though only the position is changing, and [[crates/scribe-client/src/monitor.rs#apply_saved_position]] reads it off the same `get_geometry` reply it already needs for the root window. EWMH 4.2 marks each of x, y, width and height present through its own bit in `data[0]`, and a move that sets only the position bits leaves the window manager to reconstruct the size — under `StaticGravity` that reconstruction runs through `WM_NORMAL_HINTS`, where GPUI publishes a maximum and no base, minimum, or increment. Mutter resolved the gap by collapsing the window to 1×1: mapped, listed in the taskbar, and invisible, on every start of every window that had a saved position, which is as complete an outage as the client has. Naming the size costs one word each and removes the reconstruction entirely.

A maximized or fullscreen window is placed the same way, because the window manager owns its size but not the monitor it fills — and the monitor follows the origin. [[crates/scribe-client/src/monitor.rs#apply_saved_position]] lifts the state around the move: `_NET_WM_STATE_REMOVE` of the atoms that own the placement, the `_NET_MOVERESIZE_WINDOW`, then `_NET_WM_STATE_ADD` of the same atoms. EWMH 5.7 lets one message carry both maximize properties, so the window never passes through a half-maximized state; the atoms are resolved all-or-nothing out of `_NET_SUPPORTED`, and a window manager that advertises neither pair leaves the plain move. The origin aimed at is [[crates/scribe-client/src/window_state.rs#WindowGeometry#restore_origin]] — the pre-maximize rect's, which is both on the saved monitor and where the window sits mid-sequence, falling back to the record's own origin for a legacy record that never captured one.

The state is asserted in its own right by [[crates/scribe-client/src/monitor.rs#assert_window_state]], because GPUI's X11 operation is a *toggle*. `WindowBounds::Maximized` reaches `zoom()` before GPUI maps the window, but its `set_wm_hints` call sends `_NET_WM_STATE_TOGGLE` on GPUI's X connection; Scribe's idempotent `_NET_WM_STATE_ADD` uses another connection after the map. X11 orders requests per connection, not across connections, so either can land last and a late GPUI toggle can undo the correct add.

[[crates/scribe-client/src/main.rs#x11_creation_bounds]] removes that second owner: on X11, maximized and fullscreen records create a window at their saved restore rect, so GPUI emits no state toggle, and Scribe sends the only transition as an ADD. The earliest public hook is the root-view builder after GPUI maps the platform window; Scribe asserts there before a root view exists or an application frame can paint, then [[crates/scribe-client/src/main.rs#TerminalView#apply_saved_window_state]] repeats the idempotent ADD after the placement move — and, because every one of those sends can race the window manager still managing the window, [[crates/scribe-client/src/main.rs#TerminalView#verify_restored_state]] reads the state back on the restore debounce and re-sends the ADD a bounded number of times until it lands (see [[client#Client#GPUI Client Spike#Cold Restart Restore#The state assert is verified and re-sent until it lands|the verified assert]]). True pre-map EWMH state needs an upstream GPUI creation API and remains unavailable. Wayland keeps `WindowBounds::Maximized`/`Fullscreen`, whose native request is state-setting rather than toggling through a second X connection.

What the window manager cannot be talked out of is a strut, a snap, an off-screen clamp, or a decision to use the active monitor. [[crates/scribe-client/src/main.rs#TerminalView#verify_restored_position]] therefore checks the landing rather than correcting it: once the request has had `RESTORE_DEBOUNCE` to be answered — it is asynchronous, so a reading taken beside it reports a position the window has not reached — it compares [[crates/scribe-client/src/monitor.rs#window_monitor_name]] against the monitor the record names. Same monitor is logged as a success; a different one is logged as an explicit give-up, because re-asserting against a window manager that is enforcing something real is how a placement loop starts. Nothing is checked when the record names no monitor, or when the platform cannot resolve the live one.

#### A restore never saves over the record it aims at

[[crates/scribe-client/src/main.rs#RestorePlacement]] gates geometry persistence on the restore having converged, so a misplaced restore stays a one-restart annoyance instead of corrupting the record permanently.

[[crates/scribe-client/src/main.rs#TerminalView#capture_geometry]] runs on every frame and every bounds change, and it used to arm the debounced flush unconditionally. Wherever the window manager actually dropped a restored window — right monitor or wrong — that placement was written back over the saved record half a second later, so one bad start destroyed the only position the next start had to aim at, and every placement defect became self-reinforcing.

The gate is a three-state advance: `Restoring` while [[crates/scribe-client/src/main.rs#RestoreRuntime#placement_pending]] holds, which is true while [[crates/scribe-client/src/main.rs#PositionRestore]] or [[crates/scribe-client/src/main.rs#StateRestore]] is still in flight — the state assert is restore work exactly as the move is, and a capture taken while it is in flight is the windowed reading it exists to undo — `Verifying` for one more `RESTORE_DEBOUNCE` after the landing has been checked (a window manager still nudging the window with a strut or a snap must not have that reading adopted as the user's layout), then `Settled`. A window opened without a record starts `Settled`, so nothing about a fresh window's first-frame capture changes.

While unsettled the reading is still tracked as the live geometry — the change detection needs a baseline — but it is also recorded as `saved_geometry`, which is what "already on disk" means to both [[crates/scribe-client/src/main.rs#TerminalView#flush_geometry_if_due]] and the unconditional quit-time [[crates/scribe-client/src/main.rs#TerminalView#flush_geometry_now]]. That keeps both flushes off the record without a second suppression flag, and the user's next move or resize differs from the baseline and arms the flush exactly as before.

### Window Identity And Warm Restart

Every connection names the window it wants. The server keeps a window's sessions when its client goes away, so which window a `Hello` claims is what decides whether a restart resumes the user's windows or scatters them.

An unnamed `Hello` is a *request to be given* one of the windows whose sessions outlived their client: [[crates/scribe-server/src/ipc_server.rs#resolve_window_assignment]] hands back one of them and reports the rest as `Welcome`'s `other_windows`. That makes it exactly the wrong frame for a deliberate new window — a `None` claim from [[crates/scribe-client/src/main.rs#TerminalView#open_new_window]] opened a window the user already had, while the real one stayed unopenable — so a new window mints its own `WindowId` instead. A freshly minted id is by construction not a window the server knows, so it is assigned verbatim and the window is genuinely empty.

The claim is carried on [[crates/scribe-client/src/main.rs#WindowBackend]], one per window backend, and resolved per handshake by [[crates/scribe-client/src/main.rs#IpcThread#window_claim]]: the id a previous `Welcome` already assigned this connection wins over the seed, so a redial claims its own window back. Without that, a hot upgrade — which drops every stream at once and lets all windows redial together — could hand two windows each other's session sets, because the server's "any unconnected window" pick walks a `HashSet`.

`other_windows` is what makes a restart bring *all* the windows back rather than one. [[crates/scribe-client/src/main.rs#on_welcome]] parks the ids and [[crates/scribe-client/src/main.rs#TerminalView#poll_sibling_windows]] reopens one window per id on the foreground, each claiming its own id and creating no first shell, so each adopts its own sessions instead of racing the others for them. Only the process bootstrap's first handshake may fan out: the flag is consumed there, so a redial cannot reopen a window whose own process is mid-reconnect, and a reopened window cannot fan out again.

[[crates/scribe-client/src/main.rs#open_claimed_window]] is also the target bootstrap for workspace tear-out. It prepares the named backend with `initial_session: false`, opens GPUI at the requested size and placement, and launches the IPC thread only after the platform window succeeds. A failed open therefore never claims the committed target; the server continues offering that `WindowId` through the same restored-window path on the next client bootstrap.

A deliberate new window uses the same order through [[crates/scribe-client/src/main.rs#PreparedWindowBackend#launch_if_opened]]: its backend dials only once the platform window exists, so a failed open leaves no server window holding a shell nobody can see, and a `NewWindow` action is reported failed once.

The process bootstrap is the exception and still dials first, because the handshake and first shell overlap GPUI's GPU bring-up. If that first window fails to open, [[crates/scribe-client/src/main.rs#run_terminal_app]] quits from a foreground task and `main` exits non-zero after releasing the terminal singleton; without it the windowless process held the singleton and swallowed every later launch.

The two fan-outs are mutually exclusive by construction. `other_windows` restores windows the server still holds sessions for; the `--restore-child` processes restore snapshots after the server itself died. Whichever one fires zeroes the other's count, so no window is ever opened twice.

### Hot Restart Reattach

When only the client restarts and the server survives, the whole window is rebuilt from the server's `SessionList` — and the AI half of the chrome is rebuilt there too, not left blank until the next hook event.

[[crates/scribe-client/src/main.rs#on_session_list|on_session_list]] already seeded [[crates/scribe-client/src/chrome_metadata.rs#ChromeMetadata|ChromeMetadata]] (cwd, git branch, context, shell name) and the tab strip from the list; nothing read its AI fields, so `SessionInfo.ai_state` and `ai_provider_hint` had zero consumers and a reattached client came up with no prompt bar and no indicator. [[crates/scribe-client/src/main.rs#AiChrome#seed_from_session_list|AiChrome::seed_from_session_list]] closes that: prompt history goes through [[crates/scribe-client/src/main.rs#AiChrome#restore_prompts|restore_prompts]] (so a `PromptReceived` that beat the list still wins), the retained state goes to the tracker, and the provider hint is applied last as the fallback for a session whose visible state is gone but whose provider-aware behaviour must survive the reattach. The history itself is retained server-side; see [[server#Server#Sessions#Retained Prompt History]].

Only the *first* list of a connection seeds. A later list is a topology refresh, and re-applying `ai_state` there would resurrect an attention state the user has already dismissed with a keystroke through [[crates/scribe-client/src/ai_indicator.rs#AiStateTracker#clear_attention_states|clear_attention_states]] — a purely local clear the server never hears about.

The conversation id comes from retained `ai_state` even when the pane has no prompt rows, so [[crates/scribe-client/src/main.rs#TerminalView#sync_launch_bindings|sync_launch_bindings]] can rebuild a structured AI resume binding from the shared tracker, conversation map, and retained CWD. The running provider's first live `AiStateChanged` re-announces an id the chrome already knows and does not read as a switch. `dismissed` has no wire counterpart on purpose: dismissal is a local gesture against a pane, so a reattaching client starts with the bar shown, exactly as a fresh window would.

The same reconciliation runs for existing bindings on every restore poll. A live AI state edge promotes a shell fallback or updates its provider and conversation id; explicit `AiStateCleared` demotes it to a shell; a CWD edge updates its fallback directory. Each change dirties the snapshot without replacing its launch id. A local `SessionInfo` also returns the launch id when its environment envelope belongs to this window, so a new client process retains that identity. Older servers and the first handoff from a version that did not transfer envelope coordinates return none and mint once; remote/shared clients never receive the selector.

Provider absence in `SessionList` is not treated as a clear because it is also the valid pre-hook state of a fresh AI process. A clear emitted only while this client is disconnected therefore waits for the next explicit AI edge instead of risking a false shell demotion.

This path is independent of the cold-restart snapshot below and never touches it. A surviving server means the snapshot is not replayed at all, and burning a claim to read prompt text out of it would cost a later cold restart the layout it needs.

[[crates/scribe-client/src/main.rs#reattach_visible_sessions]] restores the surviving attachments from `SessionList`. [[crates/scribe-client/src/main.rs#reattach_panes]] defers sizing for Codex and for every shared pane. Codex may repaint over restored history on `SIGWINCH`. A shared grid may reflect a smaller viewer's dimensions rather than this desktop's viewport.

Deferred panes announce a zero `TerminalSize` and skip the immediate `Resize`. The reader parks their ids through [[crates/scribe-client/src/pane_geometry.rs#ReaderGeometry#defer]] so [[crates/scribe-client/src/main.rs#TerminalView#publish_pane_sizes]] sends the next measured viewport even when it matches the previous report. Both reader attach paths decide through [[crates/scribe-client/src/main.rs#reader_attach]] and send through [[crates/scribe-client/src/main.rs#send_reader_attach]], and the view's [[crates/scribe-client/src/pane_geometry.rs#PaneGeometry]] is the only record of what the server was told. A shared pane keeps its authoritative display grid until the host sends a replacement.

On a tab switch, [[crates/scribe-client/src/main.rs#TerminalView#stream_session]] can report a measured placement directly. The reader's [[crates/scribe-client/src/main.rs#attach_session]] has no layout, so it defers sizing in a share. [[test#Visual E2E Tests#Codex reattach announces no grid]] verifies the wire behavior without running Codex itself.

#### Session list seeds the AI chrome

A `SessionInfo` carrying retained prompt history, an AI state, and a provider hint paints its prompt bar and restores the tracker's provider on seeding, and the seeded bar survives the resumed provider re-announcing its own conversation id.

#### Retained AI bindings stay structured

A retained provider, conversation id, and CWD build an AI resume binding, so the next cold restart sends structured targeted resume intent instead of launching the pane as a shell.

Pi is no exception: its conversation id is the session file its extension reports ([[server#Server#Hook Channel#Pi Extension Adapter#Session file for cold restart]]), and a retained one builds the same `Resume` binding.

#### Retained shell-tool bindings stay structured

Warm reconstruction recovers typed Pi identity from `SessionList` instead of guessing from the running process, including the compatibility shape sent to an old client.

A fresh client process has no requested-binding queue for a server-retained Pi session. [[crates/scribe-client/src/chrome_metadata.rs#SessionChrome]] retains both AI metadata and `SessionInfo.shell_tool` beside the launch id and CWD, and [[crates/scribe-client/src/main.rs#retained_session_binding]] chooses AI metadata first, then `ShellTool`, then a plain shell. A capable connection therefore preserves structured Pi state when present; an incapable or pre-Pi peer receives `ShellTool::Pi` and still writes a `LaunchKind::ShellTool` snapshot instead of silently converting Pi to bash. On a capable cold replay, [[crates/scribe-client/src/restore_replay.rs#promote_pi_replay_launches]] upgrades that legacy record to `ReplayCommand::AiFresh`, retaining launch identity and CWD while sending `AiResumeMode::New`, because a legacy record carries no session file. A structured Pi binding is written as `LaunchKind::Ai` with its session file, which a client older than the Pi provider cannot read back. See [[test#Test Harness#Pi Provider Compatibility#Fresh restore from legacy records]].

#### The server's resume command is adopted

A binding takes the server's word on its session's [[server#Server#Program Resume|resume command]], and treats silence as no word at all.

[[crates/scribe-client/src/chrome_metadata.rs#ResumeWord]] is `Unsaid` until a `ResumeProgramChanged` or a `SessionList` says something, then `Said` with the command or an explicit none. [[crates/scribe-client/src/main.rs#update_binding_resume]] folds only a spoken value into the binding. That is how a pane replayed from a snapshot keeps the record it was replayed with until its program reports again, while a quit program or a refused command clears it.

#### Live AI metadata updates restore

A live AI state edge promotes or updates the persisted binding without replacing its launch id, a partial edge that omits the conversation id preserves the last targeted resume id, and only an explicit provider-clear edge demotes it to a shell.

A fresh Pi launch stays `New` until an edge names its session file, then becomes a `Resume` of that file. A Pi that never names one (no extension, or `--no-session`) restarts fresh.

#### Codex reattach defers its grid

A reconnect gives a `CodexCode` session zero attach dimensions and no follow-up resize, while every other retained pane announces its display grid and takes the resize.

That leaves the Ink-rendered PTY unsized until the replay has restored its history, and the real grid arrives afterwards through the ordinary publish.

### Cold Restart Restore

After a local server crash the bootstrap window rebuilds its windows, workspaces, tabs and panes from persisted snapshots. Recovery belongs to the machine running the sessions.

A [[client#Remote Control|remote desktop client]] opens only the selected host window. It skips local snapshot claims and restore polling, ignores the local join id and does not open siblings from `Welcome.other_windows`. Choosing New window sends a fresh id rather than letting the host assign an existing detached window.

 persists one TOML snapshot per window under `$XDG_STATE_HOME/scribe/restore/windows/<window_id>.toml` plus a shared `index.toml`, all hardened to `0700`/`0600` because launch bindings can carry prompt text and provider conversation IDs. An OS advisory lock on `index.lock` and a temporary `bootstrap.lock` hard link serialise index mutations across client versions (see [[client#GPUI Client Spike#Cold Restart Restore#The index lock is bounded and never abandoned]]). Every snapshot write goes through a private temp file that is `sync_all`ed before the rename: rename is only atomic for data already on disk, and a power cut after an unsynced rename publishes an empty inode that cold restart replays as nothing.  atomically claims the first replayable  entry, skips non-replayable entries and entries whose snapshot did not load, and reports how many claimable windows remain. A snapshot file that exists but did not load is never deleted: [[crates/scribe-client/src/restore_state.rs#RestoreStore#keep_unloadable_entry]] leaves one that could not be read, or that a newer build wrote ([[crates/scribe-client/src/restore_state.rs#RESTORE_SCHEMA_VERSION|RESTORE_SCHEMA_VERSION]]), in place with its index entry, and renames one that does not parse to `<window_id>.toml.unreadable`. Those are fanned out as `--restore-child` processes via  only once the server's first `SessionList` proves it lost its sessions, because a server that kept them restores its own windows through `Welcome`'s `other_windows` and fanning out both would open every window twice; each child claims exactly one more entry and, gated by , never fans out again. A claim is non-destructive: the snapshot file stays on disk as the window's last good layout, its id parked in the index's `claimed` list beside a claim timestamp so it cannot be claimed again while the claim is fresh, and it is retired only when the claiming window durably writes a fresh snapshot of its own, or the user explicitly closes the window. A claim older than [[crates/scribe-client/src/restore_state.rs#CLAIM_TTL_MS|CLAIM_TTL_MS]] (15 min) whose window never flushed that superseding snapshot names a claimant that crashed or wedged mid-replay, so the next claim scan ([[crates/scribe-client/src/restore_state.rs#reclaim_stale_claims|reclaim_stale_claims]]) moves it back to the front of the claimable list — without the expiry, one mid-replay crash parked the layout in `claimed` forever and it was never restorable again. A claim whose timestamp is missing (an older client rewrote the index) is re-stamped at the scan instant, restarting its TTL rather than reading as immediately stale. A claim the window never consumed — the server kept its sessions, so nothing was replayed — is released rather than retired, because a claim the server refused names another live window's layout and deleting it is how a layout gets lost.

 rebuilds a  — the , a  map (standing in for the legacy `Pane` struct the display-only spike lacks), and the ordered  queue that re-creates each session. Before the launches dispatch, the replay sizes every pane grid from the re-applied window geometry (not the pre-restore hint) so maximized windows do not create PTYs at the startup size and stay undersized, through the same [[crates/scribe-client/src/restore_replay.rs#grid_for_rect|grid_for_rect]] the live republish uses. It also owns the Codex 0x0 exception the reconnect path applies — see [[client#Client#GPUI Client Spike#Hot Restart Reattach|Hot Restart Reattach]] — so reattaching a Codex session sends a zero-sized `TerminalSize` and the server does not pre-size its Ink-rendered PTY.  serialises the live layout and pane metadata back into a `WindowRestoreState` for the next save.

#### Live wiring in the GPUI shell

The two persisted files are driven from the running window: `ColdStart` claims and geometry before the window opens, and `RestoreRuntime` writes, replays, and clears them for its lifetime.

 runs in `main` *before* the backend connects, because the claim must happen once per process rather than once per reconnect, and because the claimed snapshot's window id is both the only key the geometry record can be found under and the window this process claims in its `Hello`. A true cold restart reaches a fresh server that has not named this window yet, and by the time `Welcome` does the window is already on screen. The loaded record goes through  and , then  turns it into the `WindowBounds` handed to `open_window` — so unlike the winit port there is no post-creation move/resize/maximize sequence to race the compositor, and no flash at the default size.  distinguishes "nothing persisted" from the default geometry, because the default is a size *hint*: opening at it would override the grid-derived startup size on every launch that never saved anything.

A launch that finds nothing claimable has no such id: it opens at the default size on the active monitor and sends an unnamed `Hello`, so the window it adopts is only named by `Welcome` — read at [[crates/scribe-client/src/main.rs#TerminalView#poll_restore|poll_restore]], well after the window is on screen. [[crates/scribe-client/src/main.rs#TerminalView#adopt_assigned_geometry|adopt_assigned_geometry]] reads that window's record once at that point and hands it to the same [[crates/scribe-client/src/main.rs#RestoreRuntime#adopt_geometry_record|adopt_geometry_record]] the seeded path uses, so the adopted window's position is re-asserted and its `RestorePlacement` is held open — which is what keeps the opening default from being flushed over the record. Without it the first flush destroyed the bounds of whichever window the server happened to hand over.

Geometry is read back off the live window by [[crates/scribe-client/src/main.rs#TerminalView#capture_geometry|capture_geometry]] through [[crates/scribe-client/src/window_state.rs#geometry_from_bounds|geometry_from_bounds]]. The size comes from GPUI's cached bounds — already logical pixels, so no scale-factor division is needed — but on X11 the origin must not: the cached origin is raw `ConfigureNotify` data, and a reparenting window manager can leave it frame-relative. Mutter answers a resize with the client's offset inside its frame and a move with an origin shifted by that same offset, which is how persisted records came to hold the frame offset `(14,49)` and a later restore landed the window at the primary monitor's top-left with its titlebar under the GNOME panel. [[crates/scribe-client/src/main.rs#TerminalView#resolve_root_origin|resolve_root_origin]] therefore takes the origin from the root-relative [[crates/scribe-client/src/monitor.rs#logical_window_origin|logical_window_origin]] (`translate_coordinates` scaled to logical pixels), re-querying only when the cached reading moves so a steady window costs no X11 round trips per paint; [[crates/scribe-client/src/main.rs#TerminalView#verify_restored_position|verify_restored_position]]'s landing check reads the same answer, which is what stopped it reporting a frame-offset "landing" for a window sitting on its saved monitor. It runs from an `observe_window_bounds` subscription (the GPUI equivalent of winit's `Moved`/`Resized`) and again on every paint, so a window that is opened and never touched still persists the size it came up at. Both files are written on a 500 ms debounce (`RESTORE_DEBOUNCE`), since a drag-resize emits a bounds change per frame and a split re-reports the tree several times while sessions arrive.

The snapshot is marked stale from , the single funnel every layout change already passes through. Prompt-history changes dirty it too: prompt rows ride the snapshot's launch records, so [[crates/scribe-client/src/main.rs#AiChrome#take_prompts_dirty|a dirty flag on AiChrome]] is drained by the restore poll into the same debounced flush — without it a prompt typed right before a crash stayed off disk until the next split, close, or tab switch dirtied the layout.  serialises the live shell into the saved format: the regions come straight from the live layout, and each strip tab's pane tree is lowered into a [[crates/scribe-client/src/restore_replay.rs#TabDrafts]] entry through the same lowering the server report uses, so panes still awaiting a session are pruned exactly as they are on the wire. A window with nothing replayable in it is *removed* from the store rather than saved blank, so the next cold start cannot claim it and replay an empty window forever.

Live prompt-bar history is threaded into that walk rather than read off the pane. The GPUI client keeps it in the IPC-written `AiChrome.prompts` map keyed by `SessionId`, so [[crates/scribe-client/src/pane_shell.rs#PaneShell#restore_snapshot|restore_snapshot]] takes the map as an argument and [[crates/scribe-client/src/restore_replay.rs#PaneRestore|PaneRestore]] carries the same [[crates/scribe-client/src/prompt_bar.rs#PromptBarData|PromptBarData]] the bar renders from, instead of mirroring three of its fields. The caller clones the map under the mutex rather than holding the lock across the walk, because the reader thread writes it on every `PromptReceived`. The five prompt fields themselves are declared once, on [[crates/scribe-common/src/protocol.rs#SessionPromptState|SessionPromptState]]: `PromptBarData` wraps it beside the local `dismissed` flag and [[crates/scribe-client/src/restore_state.rs#LaunchRecord|LaunchRecord]] embeds it `#[serde(flatten)]`, keeping the on-disk field names older snapshots were written with while the snapshot and replay conversions collapse to a field copy. Both instants are already Unix-epoch seconds there, so a frozen timer stays frozen at its original finish instant; [[crates/scribe-common/src/protocol.rs#from_epoch_secs|from_epoch_secs]] is the one place they are lifted back to a `SystemTime` for the elapsed-timer comparison. Without this the snapshot persisted `prompt_count: 0` for every pane, which is not a degraded bar but no bar at all — the render path gates the whole strip on a non-zero count.

Reading that history back is a pane-to-session hop, because the snapshot files prompts under a pane while the bar reads them out of `AiChrome` under a session, and the session does not exist until the server answers the replayed launch. [[crates/scribe-client/src/restore_replay.rs#queue_from_launch_record|queue_from_launch_record]] fills `PaneRestore.prompts` and `last_conversation_id`; the replay parks both on `RestoreRuntime.restored_prompts` keyed by pane; and [[crates/scribe-client/src/main.rs#TerminalView#seed_restored_prompts|seed_restored_prompts]] drains that map from [[crates/scribe-client/src/main.rs#TerminalView#adopt_session|adopt_session]], the one funnel every adoption passes through, into [[crates/scribe-client/src/main.rs#AiChrome#restore_prompts|AiChrome::restore_prompts]]. A `PromptReceived` that beat the adoption is newer than the snapshot and is left alone. Seeding the conversation id alongside is what keeps the resumed provider's first `AiStateChanged` from reading as a switch in [[crates/scribe-client/src/main.rs#AiChrome#note_conversation|note_conversation]], which retires a session's prompt history and its context percent whenever a state edge names a *different* conversation than the last one seen.

What a pane relaunches as is decided by its . AI shortcuts construct `LaunchKind::Ai` directly from structured provider/resume intent; commands without that intent always persist as `CustomCommand`, even when their argv invokes a supported provider. Fresh AI creates and cold-restart replays send `ai_launch: Some(...)` with `command: None`; custom launches send `command: Some(...)` with `ai_launch: None`. The binding is queued *before* the request goes out. A session whose launch id the server reported takes the binding queued under that id; one with no reported id, an older server's answer, takes the oldest by FIFO order on the single writer channel ([[client#GPUI Client Spike#Session Lifecycle#Create answers are matched by launch id]]). A session this window did not create falls back to a plain shell binding. The binding's `launch_id` leaves as `env_envelope_id`, and replay forwards the persisted id unchanged, so restore-delta staging keeps the same envelope identity across fresh and replay paths.

 gates the replay on three conditions in order: the server must have *answered* the startup `ListSessions` (latched by `session_list_seen` — an unanswered list is not an empty one), that answer must be empty (a server that kept these sessions is restored by the ordinary reattach plus the workspace-tree adoption above, and replaying on top would double every pane — the skipped snapshot's file survives on disk until the fresh layout is persisted over it), and the window must have painted once, because restored panes are sized from the measured grid area via  — the same helper the per-frame republish uses, so a restored PTY is created at exactly the size its pane will report one frame later instead of the fallback 80x24.  then replaces the whole shell with the rebuilt window and queues every restored pane as pending, and each launch leaves through , which fills a [[crates/scribe-client/src/ipc_bridge.rs#SessionLaunch|SessionLaunch]] with the pane's persisted `launch_id` so the server can hand the shell back its saved environment envelope. A new tab or pane goes out through the same single [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#create_session|create_session]]; the two cases differ only in whether an envelope already exists under the id being sent.

When the foreground adopts `Welcome`'s id, [[crates/scribe-client/src/main.rs#RestoreRuntime#adopt_assigned_window]] compares it with `RestoreRuntime.claimed_window`. A mismatch immediately drops replay and sibling fan-out and clears the local claim marker, before the `SessionList` replay gate or a due snapshot flush can run. The claimed snapshot and index entry stay intact while the fresh assigned window stays empty.

[[crates/scribe-client/src/main.rs#TerminalView#place_answers|TerminalView::place_answers]] gives each replay answer the pane that waits on its launch, as it does for a split. During a replay the [[crates/scribe-client/src/main.rs#TerminalView#reconcile_panes|reconcile pass]]'s active-session branch is gated off, because the reader's attach intent is replaced by the newest arrival. Each answer also opens its tab on top of the last, so once no pane waits [[crates/scribe-client/src/main.rs#TerminalView#finish_replay]] has [[crates/scribe-client/src/main.rs#TerminalView#show_restored_active_tabs]] put every region back on the tab its snapshot had active ([[crates/scribe-client/src/pane_shell.rs#PaneShell#take_restored_active_tabs]] follows that tab from its placeholder to its session), and the same pass settles the keyboard onto it.

A snapshot carries one pane tree per *tab*, so the replay pairs launches per tab tree rather than per region. [[crates/scribe-client/src/restore_replay.rs#ReplayLaunch|ReplayLaunch]] marks the first launch of each saved tab as `is_tab`; that one is sent as a `PendingCreate::Tab` and recreates the strip entry, and the rest of that tab's launches are `PendingCreate::Pane` answers that fill panes inside it. Until each tab's answer arrives its tree is keyed by the snapshot's placeholder session id, and `PaneShell::sync_tabs` re-keys it onto the real session the first time the strip names that tab — matched by the root's launch id. Every pane still takes its session through `adopt_session`, so a replayed pane's persisted prompt rows are seeded exactly once.

Clearing follows intent, and only a window close is destruction. A window left empty also gives up its snapshot, because its shells ended or moved to a window that saves its own. After a server crash they are gone from the first list of the new connection instead, and [[crates/scribe-client/src/main.rs#TerminalView#flush_snapshot_now]] keeps the layout that brings them back; it used to be deleted half a second after the window reconnected (`a_crashed_server_leaves_the_saved_layout`). Shells that all end while the link is down look the same to the client, so their layout is kept too. A quit ends the client while every session keeps running on the server, so it flushes the geometry *and* the snapshot: they are the window's layout and the id the next launch reclaims it by. A `CloseWindow` drops both, since the window and its sessions are gone. The whole path is asserted against the running app by .

`LaunchKind::Ai` persists the shared [[crates/scribe-common/src/protocol.rs#AiResumeMode]] directly. Moving that type out of the client does not migrate snapshots: serialized mode names remain exactly `New` and `Resume`.

#### Snapshot round-trips through disk

A saved  loads back with its window, focused workspace, workspace name, and launch records intact and reports as replayable.

#### Restore-state disk fixtures are parallel-isolated

Each disk-backed restore-state test names its root with its PID plus a process-local atomic sequence, removes a stale reused-PID root, then creates it exclusively. Parallel threads cannot share an index or window snapshot.

#### AI resume variant names stay stable

Both AI resume modes serialize to their historical `New`/`Resume` TOML names and deserialize back to the same variant.

#### Claim skips non-replayable and remaining count

`claim_first_window` drops a blank (non-replayable) entry, claims the first replayable window while keeping its file on disk, and reports the remaining count for the `--restore-child` fan-out.

The claimed id moves to the index's `claimed` list, so a repeat claim cannot double-replay it. A later `upsert_index` for the same window supersedes the claim, making the fresh snapshot claimable again.

#### Unloadable snapshots are never deleted

A claim scan drops an index entry only when its file is gone. A file that exists but did not load keeps its bytes on disk.

One that does not parse is renamed to `<window_id>.toml.unreadable` and loses its entry. One that fails to read, or that fails to parse and names a schema version above this build's, stays under its own name with its entry, so the next start or the newer build can still claim it; neither is counted in the remaining total, because a `--restore-child` fanned out for it would claim nothing. Before this, all four cases deleted the file, so an older or dev build sharing the state directory erased layouts a newer build had saved.

#### Set-aside snapshots expire

A snapshot set aside as unparsable is restamped when it is renamed and deleted by a later claim scan once it is 30 days old; live snapshots are never expired.

#### The index lock is bounded and never abandoned

Every window is its own process and all of them rewrite one `index.toml`, under an OS advisory lock on `index.lock` that the kernel releases when its holder exits or is killed.

`index.lock` is permanent. Before reading the index, [[crates/scribe-client/src/restore_state.rs#RestoreIndexLock]] also takes the `bootstrap.lock` name that legacy clients create exclusively. It refreshes the empty lock file's mtime (the legacy fallback for an absent timestamp) and hard-links it under that name. Only the advisory holder can do this, so a link to the same device and inode after a crash is immediately reusable. A separate legacy file is busy until its Unix millisecond timestamp, or its mtime if the writer died before stamping it, is over 30 s old.

Both locks share one wait budget ([[crates/scribe-client/src/restore_state.rs#IndexWait]]). A timeout returns `StateError::LockBusy` without publishing an index. The debounced snapshot flush runs on the UI thread and waits 50 ms, then marks the layout dirty again so the next debounce retries, and does not retire the claimed pre-restart snapshot until the window is in the index. The flush at quit, a closed window's removal and the startup claim have no later attempt and wait up to 5 s. An entry whose wait ran out is left for the next claim ([[client#GPUI Client Spike#Cold Restart Restore#A window the index never took is claimed once]]).

The legacy protocol cannot distinguish a dead holder from one stalled for over 30 s. The new holder checks the marker's device and inode before publishing the synced index and again before unlinking on release. A detected takeover aborts publication, and a startup claim is then abandoned because the new holder may claim the same window. The checks cannot make a legacy client's stale unlink atomic. The index stays authoritative: a snapshot it does not name is adopted only with the marker its own window left, because taking up every loose snapshot would reopen explicitly removed windows.

Tests cover bounded contention in both directions, successive final saves, explicit removal with a leftover snapshot, fresh orphan links, expired stamped and empty legacy locks, and a takeover before publication.

#### A window the index never took is claimed once

A window whose index write finds the index busy leaves an empty `<window_id>.toml.unindexed` beside its snapshot. The next claim scan adds the marked windows to the index and deletes the markers.

A window opened just before quitting could otherwise be lost: its snapshot was on disk, but no later flush would put it in the index. The marker does not depend on timestamps, because the process that held the index usually finishes its write last and would make the snapshot look older than the index. [[crates/scribe-client/src/restore_state.rs#RestoreStore#take_unindexed]] adds an entry the way a successful [[crates/scribe-client/src/restore_state.rs#RestoreStore#upsert_index]] does. The markers go only once the index is saved. Closing a window deletes its marker with its snapshot, so a closed window stays closed.

The test lets two new windows fail to reach a held index, has the holder publish its older index last, and closes one of the two. The other is claimed exactly once, and does not come back after it is closed too.

#### Stale claim reclaimed

A fresh claim shields its snapshot — nothing further is claimable — but a claim aged past `CLAIM_TTL_MS` is reclaimed at the next claim scan and the same snapshot replays again, ahead of younger unclaimed windows.

A claim whose stamp an older client's index rewrite dropped is re-stamped "now" and keeps shielding its snapshot until that restarted TTL expires, so a stampless claim never reads as immediately stale.

#### Replay rebuilds layout and queue

`prepare_replay` reconstructs the window layout, focused workspace, and accent colour, and produces one `ReplayLaunch` per saved pane carrying the workspace, launch id, cwd, and command, with pane metadata keyed by the same pane id.

#### Snapshot survives rebuild round trip

Serialising a rebuilt window with `snapshot_window_restore` reproduces the original window, focused workspace, tabs, focused launch id, and launch records, and the result is replayable.

A Pi binding keeps its session file through the write and replays as a `Resume` naming it: the file is the only thing that tells the restarted Pi which session to reopen.

#### Prompt state survives the snapshot round trip

A saved `LaunchRecord` carrying prompt text, count, and both epoch timestamps replays into `PaneRestore.prompts` as `SystemTime` values and re-serialises back to the same epoch seconds, so a restored prompt bar keeps its rows and its elapsed timer.

#### An adopted window keeps its saved geometry

Verifies a window opened without a geometry record still owes the window the server assigns it a read, and that reading the record arms the same restore a seeded window starts with instead of leaving the opening default to be persisted.

A window opened at its own record named that window in `Hello`, so it has nothing left to adopt and starts out placing itself; one opened without a record starts settled — it should persist the bounds it came up at — and only stops being settled once the assigned window's record is adopted.

#### A maximized record is asserted, not toggled

Verifies a maximized or fullscreen record queues its state for an explicit `_NET_WM_STATE_ADD`, from both halves of the restore: the window opened at the record and the window that only learned which record it has afterwards.

The second is the one with nothing to fall back on — it was never opened with `WindowBounds::Maximized` at all. A windowed record queues nothing, since it owns no atoms. A minimized record queues the state it *unminimizes into* rather than minimization itself, so a window that was maximized before it was minimized comes back as both.

#### The state assert is verified and re-sent until it lands

The add is not fire-and-forget: the first one goes out around the first paint, which can be before the window manager has managed the window at all, and EWMH's `_NET_WM_STATE` message addresses mapped windows — one sent early is dropped, not queued.

Mutter answers GPUI's map through a placement pass and a map animation, so a maximized window relaunched by a package update raced that map and came back windowed. The assert now arms a target the lifecycle task verifies on the restore debounce, re-sending the idempotent add a bounded number of times before logging a give-up; unlike the position, where the window manager's different answer is respected, the only party that asked for windowed here is the race. A record whose only work is the state also keeps the placement open, so a capture taken while the assert is in flight is adopted as baseline rather than persisted; one lost race no longer demotes a maximized record to windowed permanently.

[[crates/scribe-client/src/main.rs#TerminalView#complete_restored_state]] clears the sizing gate and notifies on both observed success and exhausted attempts. This releases deferred PTY sizing even for a cursor-hidden pane with no chrome deadline. The headless regression observes the real notification and runs the render's size-publication consumer, asserting `Resize` for both outcomes. GPUI TestWindow has no native handle, so this covers completion/notification/sizing, not actual window-manager observation; platform validation remains separate.

#### Replayed prompts reach the live AI chrome

A session seeded with a replayed pane's prompt history keeps its rows when the resumed provider re-announces the conversation id it was resumed with, and loses them only once a state edge names a different conversation.

#### Grid sized before launch

[[crates/scribe-client/src/restore_replay.rs#grid_for_rect|grid_for_rect]] computes a pane's terminal grid from the restored viewport and cell size, so a replayed pane launches at the grid it will paint at rather than at the startup fallback.

#### Codex reattach sends zero size

[[crates/scribe-client/src/restore_replay.rs#attach_dimensions_for_session]] returns a zero-sized `TerminalSize` when the caller defers sizing. This applies to Codex and to every pane on a shared reconnect.

Its one caller is the reconnect path described under [[client#Client#GPUI Client Spike#Hot Restart Reattach|Hot Restart Reattach]], which pairs the zero with a deferred republish so the pane's real grid still reaches the server — after the replay, as an ordinary resize.

#### Restore child never fans out

`is_restore_child` detects the `--restore-child` flag so a fanned-out child passes count 0 to `spawn_restore_children` and never spawns further windows.

#### A program's own resume command replays alone

A launch record that carries a program's own resume command (OSC 7577) replays that command and nothing else.

[[crates/scribe-client/src/restore_replay.rs#replay_command_from_record]] returns `ReplayCommand::Program` whenever `LaunchRecord.resume` is set, ahead of the record's `kind`, and the `CreateSession` it becomes carries only `resume_program`. The command holds the flags the program was started with; an AI launch rebuilt from `kind` would bring a Pi started as `pi -t read,grep` back with every tool.

The replayed pane's binding is a plain shell that keeps the record. The provider's first hook event promotes it to an AI binding again, as it does for a provider typed into a shell. If the server refuses the command instead, it says so, the record is dropped, and what remains is the plain shell the pane really is, not an AI launch waiting to run without its flags on the next restart.

The record is persisted as `resume = { argv = [...], cwd = "..." }` on the launch record, in the same owner-only snapshot that already holds prompt text.

#### Structured AI replay

An AI resume launch record replays as structured provider, resume-mode, and conversation-id intent with no client-built command argv.

#### Tool launch kind round-trips

[[crates/scribe-client/src/restore_state.rs#LaunchKind|LaunchKind::ShellTool]] serialises as `kind = "shell_tool"` with a `tool` name, so a snapshot written by one launch names the same tool on the next.

#### Tool replay relaunches the tool

A `ShellTool` launch record replays as structured tool intent — no argv and no AI intent — so a cold restart re-runs the tool through the same server-owned shell path a live chord uses, and the replayed pane is not handed a provider it never had.

There is no conversation to target, so unlike an AI record the replay has nothing to resume: it is the fresh launch again.

#### Replayed workspace regains its project root

A cold restore starts without a project root. [[crates/scribe-client/src/restore_state.rs#WorkspaceSnapshot]] omits this server-owned field so a change to `workspaces.roots` can take effect on restart.

The server tracks every session's directory, but only the shown tab's root session controls the region's project. Switching tabs can therefore change `WorkspaceNamed` without another shell prompt. A hidden tab changing directory updates its group without replacing the visible board or CI runs. See [[server#Server#Workspaces#Auto-Naming]].

`SessionList` seeds [[client#Client#GPUI Client Spike#Project groups in one region]] before every tab has attached. `Subscribe` replays attached sessions' directories under [[server#Server#Workspaces#CWD Fallback Detection]]. [[crates/scribe-client/src/pane_shell.rs#PaneShell#apply_workspace_info]] applies the server's region root independently of whichever split pane has keyboard focus.

#### A split tab survives snapshot and replay

A snapshot written from the live shell and replayed into a fresh one keeps each tab's split, the tab its region shows, and the pane focused inside a split.

The case pinned is the one a per-region shortcut gets wrong: two tabs in one region, the shown one plain, the hidden one split with its second pane focused. The saved panes must come back in pane order, one root launch per tab.

### Pane Grid Sizing

The client owns no PTY, so the `cols`x`rows` it publishes *is* the terminal's width, and it must equal the grid the pane paints down to the column.

An application right-pads to what the ioctl reports, so one column of overspend wraps every full-width line.

[[crates/scribe-client/src/restore_replay.rs#grid_for_rect|grid_for_rect]] is the one grid formula in the client. The live republish ([[crates/scribe-client/src/main.rs#TerminalView#grid_size_for|grid_size_for]]) and the cold-restart replay both resolve a pane through it, so the size a PTY is created at and the size it is later resized to cannot come from different arithmetic. It takes the largest whole cell count that *fits* — `cols * cell_width <= width` — rather than dividing and flooring, because at fractional cell metrics the `f32` quotient can round up over the boundary: at `cell_width = 6.3` and `width = 428.4` the quotient floors to 68 while only 67 columns fit.

What it is handed is the rect the pane *paints* into, produced by [[crates/scribe-client/src/main.rs#TerminalView#painted_pane_rect|painted_pane_rect]]. Three bands live inside a placement rect and none of them belong to the PTY: a lower region's tab bar (already taken off by [[crates/scribe-client/src/pane_shell.rs#PaneShell#content_rect|content_rect]] at the live resolved `tab_height + tab_bar_padding` before placements are returned), the one-pixel hairline border every pane card draws plus the 10px content padding inside it (GPUI hands taffy both as box insets, so the child's content box is 22px smaller on each axis), and the pane-internal prompt strip. Reserving neither the border nor the strip is how the client came to report more columns than it renders.

Nothing derived from the [[crates/scribe-client/src/main.rs#TerminalView#pane_viewport|pane_viewport]] fallback may be published. Before the measuring canvas has reported a rect, the only viewport on offer is the nominal `COLUMNS`x`ROWS` box, which differs from the real band by whatever the chrome takes; publishing it announced a grid the window never had and corrected it a frame later, and every application that had already padded a line to the first width wrapped it against the second. [[crates/scribe-client/src/main.rs#TerminalView#publish_pane_sizes|publish_pane_sizes]] reads [[crates/scribe-client/src/main.rs#TerminalView#measured_pane_viewport|measured_pane_viewport]] and says nothing until the probe has measured one. The fallback stays for the paint path alone, which has to draw something on the first frame.

#### Published grid fits the painted pane

Across fractional cell metrics and a sweep of pane widths, the computed grid always satisfies `cols * cell_width <= width` and is the largest one that does.

So a line of exactly `cols` characters occupies one painted row, with no dead column left at the right edge.

#### Divide and floor overruns the pane

At `cell_width = 6.3` and a pane 428.4 pixels wide the `f32` quotient floors to 68 columns, one more than fits; the exact-fit search returns 67. This is the regression that made right-padded status output wrap.

### GPUI Layout Entities

The GPUI rebuild ports the two-level split tree into a `lib` target alongside the scaffold binary, so the pure trees and their entity wrappers are library API covered by `#[gpui::test]` headless suites.

The pane split tree is [[crates/scribe-client/src/layout.rs#LayoutTree]] (binary `Leaf`/`Split` nodes, ratios clamped 0.1-0.9, spatial-overlap directional focus with edge wrap). The workspace split tree is [[crates/scribe-client/src/workspace_layout.rs#WindowLayout]], whose `WorkspaceSlot` carries accent color, name, and project root and nothing else: the running window's tabs live in `TabSessions`. A cold-restart snapshot carries its tabs beside the layout in [[crates/scribe-client/src/restore_replay.rs#TabDrafts]], one [[crates/scribe-client/src/restore_replay.rs#TabDraft]] per saved tab; its `focused_pane` is what the snapshot saves or saved, while the live focused pane is the shell's own. The slot used to hold that tab list itself, as a scratch form filled only around a snapshot, which twice drew work and runtime reads onto a model the running window never used.

#### Pane Tree Model

[[crates/scribe-client/src/pane_tree.rs#PaneTree]] is a `gpui::Entity` wrapping a `LayoutTree`. Every structural mutation calls `notify()`, which repaints the window drawing it; nothing is emitted.

 re-equalizes every ratio after a split lands, so all panes in the tab immediately rebalance to equal space, while  promotes the closed pane's sibling into the freed extent and preserves ratios outside the changed subtree. `close` refuses to remove the sole root leaf.  remains the explicit balance action,  clamps to 0.1-0.9, and `find_pane_in_direction` resolves directional focus (with edge wrap) without mutating or notifying.

#### Workspace Tree Model

[[crates/scribe-client/src/workspace_tree.rs#WorkspaceTree]] is a `gpui::Entity` wrapping a `WindowLayout`: region topology plus each slot's name, accent, and project root. It holds no tabs and emits no events.

Every mutation calls `notify()`, which repaints the window drawing the tree. Those mutations are workspace split, region rename and removal, focus change, workspace ratio change (clamped 0.1-0.9), in-place slot edits via `update_slot`, and workspace-pill rearrangement through [[crates/scribe-client/src/workspace_tree.rs#WorkspaceTree#rearrange_workspace]].

The `ReportWorkspaceTree` payload is not produced here. [[crates/scribe-client/src/pane_shell.rs#PaneShell#wire_tree]] takes the topology from `WorkspaceTree::to_tree`, whose leaves are empty, and fills each region's ordered tabs, pane trees, and `active_tab_index` in from `TabSessions` and the per-tab `PaneTree` entities. The binary sends it from `report_workspace_tree` after each layout change. The surviving selection after a tab leaves is settled by [[crates/scribe-client/src/tab_session.rs#TabSessions#remove]] through the shared [[crates/scribe-common/src/protocol/tree.rs#active_tab_index_after_departure]].

[[crates/scribe-client/src/workspace_layout.rs#WindowLayout#rearrange_workspace]] applies the shared `WorkspaceTreeNode` extract/insert/swap operations, then lowers the edited topology back over the existing client-owned slots. Edge moves therefore re-equalize ratios; center swaps preserve shape and ratios; tab state, pane layouts, metadata, active-tab selection, and the moved workspace's focus stay attached to their IDs.

[[crates/scribe-client/src/workspace_tree.rs#WorkspaceTree#set_workspace_id]] renames a region and [[crates/scribe-client/src/workspace_tree.rs#WorkspaceTree#remove_workspace]] drops one, both notifying like every other mutation. The shell needs the first because it builds its region before the server has named a workspace, and the second when a region's last pane closes.

### GPUI Pane And Workspace Shell

 is what makes the two split trees above reachable from the running binary: it owns the window's one  plus one dormant  per strip tab, keyed by that tab's root session. A workspace region renders only its active tab's tree.

Two layers, matching the chrome Scribe has always had. A workspace region is a slice of the window with its own accent colour; panes are the splits inside one region. `workspace_split_*` moves the outer divider and `split_*` the inner one, and each focus family moves within its own layer. Every pane hosts at most one session, and the focused pane of the focused region is the pane keystrokes, the status bar, and the tab strip follow —  is the single place that alignment is re-established after any focus move.

The shell holds no pixel state. Callers pass the grid area's measured pixel rect () plus the live resolved tab-row height, so the layout stays a pure function of the trees, chrome input, and the window the grid actually got. The rect is reported by a measuring canvas in  because the grid is the one flex-grown band and its height is whatever the chrome bands leave over — the prompt strip comes and goes with the pane's prompts, so no arithmetic on the window size can predict it. Before the first frame reports anything, the fallback is the nominal grid at the current  metrics, which is exactly the size the window opens at.  resolves that viewport into one  per leaf, shrunk through [[crates/scribe-client/src/pane_shell.rs#PaneShell#card_rect]] into its pane card: adjacent panes keep 6px of window ground between them (3px per side) and every pane keeps a 6px margin to its region's content edge. The inset lives inside `placements` — the one per-frame resolver — so paint, published PTY sizes, dividers, and hit-tests shrink together by construction.  lowers those cards onto absolutely positioned children whose offsets and sizes are *fractions* of the grid area — so the ratios survive any window size without the view measuring device pixels. Every pane card carries its own theme-background fill (skipped default-bg cells reveal the card, never the ground), an 8px corner radius, a hairline border, and 10px of content padding between that border and the glyphs — subtracted again in `painted_pane_rect` so the PTY is never told about columns the padding consumed; the focused pane's border takes the workspace's effective accent ([[crates/scribe-client/src/main.rs#TerminalView#region_accent]]) — the layered chrome mock's bright focus ring — while resting panes wear a whisper edge, the divider tone at 40% of its own alpha, so a resting seam reads as a card edge rather than a drawn line. The radius rounds the card's own fill and border, but children paint under GPUI's rectangular content mask, so a full-background application's corner cells can square off the curve — an accepted ceiling until corner radii are threaded into the grid's corner cell-bg quads. The prompt strip paints its own background under that same mask, so its outer corners take the card radius themselves (top or bottom per `terminal.prompt_bar_position`) rather than squaring off the corner they sit in. The grid band behind the cards uses the tab strip's `tab_bar_bg`, so the gaps and the strip form one surface. [[crates/scribe-common/src/theme.rs#ground_tone]] steps the theme background to 80% before [[crates/scribe-client/src/main.rs#TerminalView#theme_palettes]] applies any remote tint. A black or near-black background has nothing left to darken, so below a small brightness floor the ground lightens by a fixed step instead: the layer split survives in both directions, and only which side is darker flips. A pane whose session is still in flight — a restore replay, or a fresh split awaiting `SessionCreated` — paints [[crates/scribe-client/src/main.rs#pane_skeleton]] instead of an empty grid: quiet bars that set the card's layout expectation, breathing on the CI trace's 1.2s cadence because waiting is the same kind of liveness, rendered static under the shared animation policy, and replaced wholesale by the session's first frame.

 resolves pane and workspace-region divider geometry over that same viewport, but no divider line is painted — the gaps stay bare window ground, per the layered chrome mock, and a workspace divider's full 4px-tolerance hit band carries GPUI's native left-right or up-down resize cursor as the only visible affordance. The grid pointer path claims either divider before terminal selection, maps motion through the matching ratio helper, then writes the ratio through  and republishes both adjacent pane sizes.

The pane tree and the workspace tree keep their own node types, because a workspace leaf is a whole slot, but what does not depend on the leaf is written once. [[crates/scribe-client/src/layout.rs#Rect#split]] is the only split geometry, [[crates/scribe-client/src/layout.rs#clamp_ratio]] the only ratio bounds (0.1 to 0.9, whether the ratio comes from a drag, a restored layout or the wire), and [[crates/scribe-client/src/divider.rs#divider_rect_between]], [[crates/scribe-client/src/divider.rs#hits]] and [[crates/scribe-client/src/divider.rs#ratio_at]] the divider line, its pointer target and the drag-to-ratio mapping for both levels. Through the small [[crates/scribe-client/src/layout.rs#SplitNode]] trait both trees also share [[crates/scribe-client/src/layout.rs#set_ratio_between]], which finds the one split holding a named leaf on each side, plus leaf-count equalizing and the first-leaf lookup that names a divider. The directional-focus distance tests are shared too; each tree still chooses its own wrap viewport (the bounding box of the pane rects, the caller's viewport for workspaces).

Which tab bar is under a drag pointer has one answer. [[crates/scribe-client/src/pane_shell.rs#PaneShell#tab_bar_bands]] names every region's band from the single top-row test (a region whose top is at the grid's top paints its tabs in the titlebar, any other in its own bar), and [[crates/scribe-client/src/main.rs#TerminalView#window_tab_bands]] places those bands in window coordinates. The tab-drag helpers that find a bar's rect, the bar under the pointer, a drop's landing slot and whether the pointer is over any bar are lookups in that list. A pointer on a band's or a region's far edge still counts, through [[crates/scribe-client/src/layout.rs#Rect#contains_inclusive]], because a drag pointer is often clamped there.

Workspace pills now route through [[crates/scribe-client/src/workspace_drag.rs#WorkspaceDrag]], a pure idle → armed → dragging/tear-armed lifecycle. Every frame re-tests the last delivered pointer against live workspace rects and divider hit bands, so ghost and zone previews are level-triggered rather than stale hover caches. A pointer move and that per-frame re-test gather their inputs in one function, [[crates/scribe-client/src/main.rs#TerminalView#apply_workspace_drag_update]], so a rule about what a drag may resolve holds for both: while a sibling window stacked over this one owns the pointer, neither resolves a local zone under the sibling's preview. Release returns any actionable tree edit while resetting the drag to idle; the caller then uses [[crates/scribe-client/src/pane_shell.rs#PaneShell#rearrange_workspace]] and the existing `ReportWorkspaceTree` path. Escape, blur, disappearance, source/self drops, dividers, chrome, and tear-armed release clear the drag without a tree report.

[[crates/scribe-client/src/workspace_drag.rs#WorkspaceDragMotion]] carries only transient feedback after that lifecycle changes: old zones fade out, live zones fade in, successful drops settle the ghost onto the moved region, and cancelled/no-op releases snap it back to the grab point. Both durations resolve through [[crates/scribe-client/src/animation.rs#AnimationSettings]], stay at or below the 150ms `MAX_TRANSITION`, and collapse to no transient layer when `appearance.animations` is false or `SCRIBE_DISABLE_ANIMATIONS` is truthy. The drag source leaves the pill press in GPUI's bubble path so native `on_drag` can record it; the titlebar tracks that press separately to suppress compositor window movement without stopping GPUI's threshold listener.

[[crates/scribe-client/src/workspace_drag.rs#DragProbe]] is constructed once from `SCRIBE_DRAG_PROBE`. When disabled it stores no timestamps and emits no tracing. When enabled, each delivered workspace-drag pointer update stamps ingestion and a priority-3 deferred paint callback emits `input_to_paint_us`, closing the measurement at overlay paint rather than render-tree construction.

The command palette adds five client-local workspace actions. Its four distinct directional labels carry one `FocusDirection`-backed action that calls [[crates/scribe-client/src/pane_shell.rs#PaneShell#move_focused_workspace_in_direction]], which uses the same extract/insert operation as its matching drag edge but does not wrap at a window edge; a no-neighbor action leaves the tree unchanged and logs feedback. The new-window action enters the same correlated transfer coordinator as a tear-out, with the focused workspace and source size but no cursor placement. They are palette-only: no `KeybindingsConfig` or settings surface is added.

 closes a pane inside the tab's own tree; a tab's *sole* pane answers  `LastPane` and the caller falls through to closing the tab, which closes every session in that tab's tree. A region collapses only once its last tab is gone:  is the shared removal path, so an exited session's pane, an emptied tab and a tabless region all retire the same way a deliberate close does. A tab whose own session exits while its splits are still running re-anchors onto a surviving pane — the same rule `prune_workspace_node` applies to the persisted tree — and the strip takes that pane as the tab through [[crates/scribe-client/src/tab_session.rs#TabSessions#promote_pane]], so live split sessions can never be stranded in a tree the strip no longer reaches.

### Pane Session Reconciliation

The two halves of the truth move on different threads — the IPC reader owns the session list, the GPUI thread owns the split trees and the focused session — so  settles them once per frame rather than letting the reader touch GPUI entities.

The reader publishes a session in a fixed order: its launch id, its strip entry, then, for a tab, the focus intent. A pass reads those once each in the reverse order, so a session an intent names is in the strip and a session in the strip has its launch id. [[crates/scribe-client/src/session_focus.rs#SessionFocus#take_up]] comes first and an intent posted later waits for the next pass, as does any session filed after the strip was read: [[crates/scribe-client/src/main.rs#TerminalView#sync_edited_strip]] skips the pass's second tab sync when there is one. Reading the launches first let a split's answer land in between and be placed without its launch, over the session of the focused pane.

A split's answer posts no intent. Which pane has the keyboard is the layout's to say, and the split may sit in a tab the user has left: a key pressed before the next frame used to reach that hidden shell. A tab is only ever adopted into an empty pane of its own tree ([[crates/scribe-client/src/main.rs#TerminalView#tab_adoption_pane]]), never over another tab's session.

Three things can be out of step. The root region starts on a client-minted `WorkspaceId` because the shell exists before the first `Welcome`, and adopts the server's through  once a `SessionList` names one. A pane whose session exited is retired by . And a split's `CreateSession` answer is identified by the request it claims from the sink's queue of unanswered creates, by launch id when the server names it and oldest first otherwise: `PendingCreate::Pane` is recorded through [[crates/scribe-client/src/tab_session.rs#TabSessions#insert_pane]] and never reaches [[crates/scribe-client/src/tab_session.rs#TabSessions#insert_active]], so it goes straight into the pane the split queued. `PendingCreate::Tab` answers alone enter the strip — including the seed session of a `workspace_split_*`, which is a tab of its new region. Each strip tab owns its own pane tree; [[crates/scribe-client/src/pane_shell.rs#PaneShell#sync_tabs]] gives every tab of every *visible* region a tree and points each region at the tab the strip shows, and switching tabs swaps the whole tree and streams all of its panes rather than adopting a tab into the outgoing focused pane. The active-session adoption is gated by [[crates/scribe-client/src/main.rs#tab_adoption_candidate]]: only a session assigned to no tab tree at all — shown or dormant — is ever adopted, because an assigned session has a home and showing it is a tab switch. Without that gate, focus-follows-mouse could re-activate the outgoing session in the frame a fresh tab's empty tree took its region, adopt that still-assigned session into the new tab's own pane, and orphan the new session — a "new" tab painting the old content, with clicks on it looking dead because the strip had nothing left to change. Sessions named in a server tree's `pane_trees` are filed as pane sessions before the list rebuilds the strip on reconnect, while sessions in `SessionList` but in no tree remain ordinary tabs. The invariant is: **a pane split never adds a strip tab; tabs own pane trees**.

The exit path is region-scoped end to end. [[crates/scribe-client/src/tab_session.rs#TabSessions#remove]] refocuses onto the nearest surviving tab of the exited tab's own region and stops there; a region that runs out of tabs is dropped rather than handing its selection to a strip neighbour. The same region-local departure clamp handles an optimistic `MoveSession` re-file and an authoritative `SessionList` re-file, including an atomic tab-subtree transfer: its source retains the shown session by identity, or when that session departs keeps its successor at the removed slot (the predecessor at the end), rather than resetting to tab 0. Pane sessions are re-filed from the authoritative tree before that list is folded in, so the tab root and every split child converge together without any `MoveSession` sequence. The optimistic split-seed move still appends and selects the tab in its target region. The reader never writes the focused session. It posts an [[crates/scribe-client/src/session_focus.rs#AttachIntent]] only when that exited session was the attached one: the same-region refocus target it attached, or a clear when there is none. The server sends `SessionCreated` only to the connection that created or attached the session, so a session this window neither asked for nor lists does not arrive that way; were one to, [[crates/scribe-client/src/main.rs#open_created_tab]] attaches it like any new tab. Either way the exit bumps the redraw generation itself: a background tab's exit reaches neither the attach nor the status path that used to bump it, so its tab strip repainted only on the next unrelated tick. [[crates/scribe-client/src/pane_shell.rs#PaneShell#retain_sessions]] keeps a region's emptied tree alive when its workspace still holds tabs, so a hidden tab is never orphaned by its shown sibling's exit; only a tabless region collapses and is closed on the server. The reconcile pass is the one place an intent becomes focus: after taking the intent up, [[crates/scribe-client/src/session_focus.rs#SessionFocus#settle]] keeps a current session that still has a tab and otherwise takes the shell's surviving focused pane, before adoption. After adoption and the fills, [[crates/scribe-client/src/main.rs#TerminalView#align_focus_with_layout]] brings the focused session and the window's pane focus back together: a tab the reader attached in this pass that sits in another region, in that region's focused pane, takes that region's focus with it (a tab opened into a region the user was not in), and otherwise the keyboard follows the layout. A session that went into a pane some request queued never moves region focus ([[crates/scribe-client/src/main.rs#TerminalView#adopt_focused_session]]): a split or a workspace split's seed answered after the user moved on only fills its pane. Following the layout means a tab that takes over after an exit is typed into in the pane it last focused and a replayed window in the pane its snapshot focused. The keyboard only follows a focused pane that holds a live session, so while a workspace split's new region waits for its seed the ring stays on it and the old region's session is still typed into. A focused session whose pane sits in a tab no region shows cannot be typed into on screen, so the keyboard follows the layout there as well: a split answered after its tab was left, and the tab left behind by a switch to a tab whose pane had no session yet. `sync_tabs` then swaps the region onto the tab the strip refocused, and [[crates/scribe-client/src/main.rs#TerminalView#fill_empty_region_panes]] hands each still-empty pane *its own tab's* session — tab-scoped, so a refill can never paint one tab's session into another tab's pane — streaming it via attach/subscribe without touching the active session ([[crates/scribe-client/src/main.rs#TerminalView#stream_session]]) so an unfocused region repopulates without stealing the keyboard.

Root-ID adoption settles before the `WorkspaceInfo` answers the reader parked,
so initial metadata matches a server-owned region instead of being discarded as
unclaimed. Metadata still precedes pane/session adoption, allowing a workspace
split's answer to re-key its region before that region claims its new session.
`SessionList` workspace entries join the same ordered queue, so reconnects
restore each slot's name, accent, and project root without waiting for another
CWD change. See .

#### Answers are placed first

Each pass gives every arrived answer the pane that asked for it before it retires, syncs or adopts anything, so no later step can take the pane or the session for something else.

Placing them later, after the tab trees, broke in several ways. A split and a new tab answered within one frame put the new tab's session over the split tab's own, and closing the old tab then ended the new tab's shell. A split answered in the frame its tab's first shell ended was left in a tree no strip tab reached.

[[crates/scribe-client/src/main.rs#TerminalView#place_answers]] never closes a session and never leaves one unseen. When a tab loses its last shell while a split in it still waits, [[crates/scribe-client/src/pane_shell.rs#PaneShell#sync_tabs]] keeps the tab's tree as an orphan, as it does for a restored tab whose root was refused, and the split's session takes the tab over. A session whose pane left the layout in some other way becomes a tab of its region. A tab whose region has gone joins the focused region, beside the tab there. Either way [[crates/scribe-client/src/main.rs#TerminalView#promote_in_background]] leaves the tab on screen and the keyboard alone.

### GPUI Workspace IPC

A workspace region is a *server* concept: it owns the id, the accent colour and the name. The shell's regions are therefore reconciled with the server over four client frames and one server answer, rather than staying client-local layout.

`workspace_split_*` opens the region client-local (only the server may allocate a `WorkspaceId`, and `CreateWorkspace` carries none) and immediately sends .  queues the region as awaiting a server workspace, so the answering `WorkspaceInfo` can be matched to the region that asked by the FIFO order of the one ordered writer channel — which is the only correlation available, since the request names nothing.

That answer arrives on the reader thread, where  splits it in two. The display name goes straight into the shared  the status bar renders its workspace segment from — the same store `WorkspaceNamed` writes, so the two channels cannot disagree — and an absent name clears it. The id, accent and project root are parked for the GPUI thread, because a region is an entity the reader must never touch. Live `WorkspaceNamed` updates park their project root through the same path while retaining the region's existing accent.  drains them at the top of the reconcile pass and  folds each onto its region: a known id is a metadata refresh, an unknown one re-keys the oldest waiting region, and anything else is reported as unclaimed rather than silently renaming an unrelated region.

Draining before the session adoption below is what makes  work. The session a workspace split seeds is necessarily created through the workspace the tab strip was pointing at, because the new one does not exist yet; once the pane that adopts it turns out to sit in another region,  tells the server so and re-files the strip entry, so a later split seeds its session in the region the user is actually looking at.

Collapsing a region sends . Both removal paths report it — a deliberate `close_pane` through `::Removed` and an exited session through  — and only regions the server itself minted are ever named, because the server has never heard of a client-minted id.

Every one of those mutations ends in , which sends  with the tree  serializes. The topology comes from the  that owns it and the per-region payload from the shell's tab-owned pane trees: `session_ids` contains only strip tabs, and each matching `pane_trees` slot carries that tab's split while its child sessions remain out of the strip. Panes still waiting for a session are pruned rather than serialized under a synthetic id, so a reconnect cannot restore a pane pointing at a session that never existed. Because the report is called from paths that fire far more often than the topology moves, the throttle is an exact equality check against the last reported value — which is sound precisely because that value *is* the wire payload.

A committed same-window tab move is the one later `SessionList` that can change workspace filing without adding a session. [[crates/scribe-client/src/main.rs#park_server_topology]] compares the incoming workspace IDs with the reader's prior registry and parks that tree; [[crates/scribe-client/src/main.rs#TerminalView#adopt_server_topology]] then rebuilds the two regions from the authoritative leaf payload, restores tree order and each `active_tab_index`, and re-focuses the pane named by the still-live current session of `SessionFocus`. This is the same adoption path reconnect and handoff use, so the live commit and both recovery paths cannot drift.

### Per-Pane Grids And Sizing

A split window shows several live terminals at once, so  keys one  per session instead of folding every pane into a single grid.

The coalescing drain already carries a `SessionId` with every batch, so  advances the grid the batch names and a background pane's burst can never land in the focused pane's scrollback. `PtyOutput` / `SessionReplay` / `ScreenSnapshot` are gated on the set of attached sessions () rather than on the single focused one, because every pane streams.

#### Scrollback capacity

Each display grid is built with the configured `terminal.scrollback_lines`, the same capacity the server builds the session's own grid with, clamped to the shared [[crates/scribe-common/src/config.rs#MAX_SCROLLBACK_LINES]].

[[crates/scribe-client/src/main.rs#apply_scrollback_capacity]] runs when a window reads its config and on every config reload: it records the capacity on [[crates/scribe-client/src/terminal.rs#PaneGrids]] for panes minted later and applies it to live panes through [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#set_scrollback_lines]]. A shrink that drops rows clears that pane's selection and shifts its prompt marks, as a server-driven trim does, and pulls the vi cursor back inside the surviving history before the new frame is published. The settings stepper is bounded by the same maximum.

An alternate-screen program hides the primary grid, whose dropped rows could then not be counted. The capacity is held until the pane is back on the primary screen, where the first parse step applies the latest value and counts the rows as evictions, so prompt marks stay on their rows.

#### Parsing off the registry lock

A VTE parse is the longest thing the client does with a lock held, so [[crates/scribe-client/src/terminal.rs#PaneGrids]] guards only its own map and every parse runs with that lock released.

Each entry is a [[crates/scribe-client/src/terminal.rs#PaneGrid]] behind an `Arc`: [[crates/scribe-client/src/main.rs#resolve_batch_panes]] resolves a whole batch's panes under one short registry lock and releases it before a single byte is parsed, and [[crates/scribe-client/src/main.rs#live_panes]] does the same for the expiry sweep. Forgetting a session therefore never waits on the batch being parsed into it — the removed handle simply outlives the map entry.

Each pane has two independently locked halves. [[crates/scribe-client/src/terminal.rs#PaneStream]] holds the parser, grid and sync-frame queue. [[crates/scribe-client/src/terminal.rs#PaneFrame]] publishes content, geometry, selection, scroll metrics and input modes together. While parsing runs, keys use the last complete frame. [[crates/scribe-client/src/terminal.rs#PaneGrid#with_stream]] folds pending viewport changes into publication. Typing can clear a selection or request the live bottom without waiting for a long replay or a subsequent echo.

The snapshot itself is shared rather than copied: [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#make_content]] publishes an `Arc<Content>` that the projection, the pane element and every reader hold by reference, so republishing after a parse is a refcount bump instead of a copy of every painted row.

Building that snapshot is the expensive half, and it is charged per presented burst rather than per parsed frame. [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#advance_output]] only marks the snapshot stale; [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#publish_content]] rebuilds it once, at the end of the drain pass, which is the only state a redraw can show.

Two orderings hold the design together. Nothing on the paint path takes a pane's stream lock: a frame that had to queue behind a parse is a dropped frame. And the prompt-mark store is always taken *inside* a pane lock, the order the drain takes them in when it anchors a mark against the grid it just advanced — [[crates/scribe-client/src/main.rs#TerminalView#jump_to_mark]] follows the same order for exactly that reason, because the inversion is the one that could deadlock a jump against a firehosed pane.

#### Pane-grid cached-view decision

Pane content is now retained per placement, with independently repainted overlays and damage-backed row preparation. The root remains the layout, focus and input controller.

[[crates/scribe-client/src/main.rs#TerminalView#capture_pane_frames]] freezes one immutable `PaneFrame` per visible session after sizing and split-scroll synchronization. It publishes visibility first, using the same placements it then captures. A concurrent commit is therefore either included in the frozen publication or requests the next frame; revealing a hidden tab cannot discard its final wake. The freeze is a value, [[crates/scribe-client/src/main.rs#FrameSnapshot]], that the frame owns and passes to whatever paints from it, together with the session the layout focuses; [[crates/scribe-client/src/main.rs#TerminalView#focused_session]] and [[crates/scribe-client/src/main.rs#TerminalView#pane_frame]] are always the live answers event handlers use. Text, image scene, selection, viewport metrics and IME cursor all read that publication, including a stable absence when a pane has not published yet. Parser locks are not held while preparing or painting it.

[[crates/scribe-client/src/terminal_element.rs#PaneContentView]] owns the base layer for a pane identity. Its key covers row identities, font, palette/opacity, find spans and colors, viewport mapping, image scene/session/active-source ownership, admission readiness and atlas drops. Bounds, clipping, inherited text style and window refresh are also checked by pinned GPUI. GPUI's bounds-change path refreshes on DPI changes. A changed child mounts live in the current root frame; unchanged children mount cached through [[crates/scribe-client/src/main.rs#mount_synced_view]]. No in-render child notify is relied on to invalidate a stale cache.

Selection, hover/annotation, cursor, split-scroll seam, jump control, scrollbar and IME remain an uncached overlay canvas. IME registration therefore runs every frame. AI borders and other chrome do not enter the content key. The base keeps all image/background/text phases in their original order; overlays stay above them. Row colors and `ShapedLine`s are retained across base rebuilds when row identity and preparation style are unchanged. Image sources remain window-owned, not row-owned; missing admissions retry on a later frame and atlas drops invalidate cached bases.

[[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#make_content]] captures Alacritty damage only at publication and resets it after the new snapshot is built. Skipped/coalesced parser advances never reset damage. One rule covers the plain viewport, the split-scroll pin and a mirror's history: a row is reused when it showed the same grid line in the previous snapshot and that line is not damaged. Full damage (a scroll, clear, resize or screen switch) and image scrolls reread every row. [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#damaged_lines]] reads the damage with the grid's display offset briefly at zero, because Alacritty otherwise leaves out the live lines below a scrolled viewport, which are the ones the pin shows. It also counts the line above each damaged one, since overwriting a wide character can clear a spacer flag there undamaged. Reread viewport rows are compared with the old ones. Equal rows retain their `Arc` identity, so even cursor-only damage does not reshape text. Selection and vi cursor are explicit snapshot state, not inferred from Alacritty damage.

[[crates/scribe-client/src/main.rs#drive_redraws]] waits on one per-window coalesced signal or the nearest eligible deadline, pacing background requests at 16 ms while direct input remains prompt. Every generation producer uses the signal. Output activity updates AI continuity without an unconditional root notification; hidden bursts, pacer commits and sync expiry still parse and publish but only placed sessions request grid frames. Showing a hidden session reads its latest complete publication.

AI pulses use elapsed wall time and each workspace's winning placed border state only, respecting `pulse_ms=0` and reduced motion. Cursor edges use 530 ms only when a shell cursor is paintable. Hints and scrollbar fades use deadlines. Live visible prompt/CI elapsed labels request one-second chrome updates, configured status samples two-second updates. Lifecycle/config polling stays separate, including restore verification, stale AI cleanup, board hover expiry and persistence. GPUI-owned animations and existing toast tasks keep their own scheduling.

Cached paint replays GPUI primitives and scene sorting; it is not retained GPU pixels. WGPU still clears the full render target. Backend retention and partial presentation are outside this change. The opt-in probe and workload procedure are documented in [[rendering#GPUI Ported Rendering Logic#GPUI Colour Semantics#Repaint Optimization Boundaries]]. No CPU/GPU savings are claimed before matched workload measurement.

The earlier `scribe-goa4.1` investigation deferred implementation because a faithful caching-on variant required this refactor. Its following caching-off measurements remain historical controls, not evidence for the new cache.

The measurable control used commit `18db2d5ac5532962feec34ebc7b5b4cde23129a7` and the same caching-off `target/release/scribe-client` for both sequential rig arms. This preserves the current board/panel caching from `e42757e` and measures only same-commit run-to-run variation:

```bash
PS4='+TRACE:${LINENO}: ' bash -x tools/perf-ab-rig/run-perf-ab.sh \
  --live --scroll-only \
  --new-client target/release/scribe-client \
  --old-client target/release/scribe-client \
  --scribe-test target/release/scribe-test \
  --out test-output/scribe-goa4.1/perf-control.md
```

The unpaced `seq 1 100000000` scroll produced 470 `frames` and 0 `dropped_frames` over 7845.041 ms (59.910 fps) in the first arm, then 471 `frames` and 0 `dropped_frames` over 7847.748 ms (60.017 fps) in the repeat. The fps spread was 0.18%, below the rig's documented 10% run-to-run noise allowance. This is caching-off control evidence only, not an A/B result; therefore there is no measured improvement that can clear the greater-than-10% implementation threshold.

Host load was recorded around the run on a 64-logical-CPU host: load average `23.43, 19.67, 17.05` at `2026-08-22T20:26:51Z` and `18.11, 18.73, 16.82` at `2026-08-22T20:27:22Z`. Top consumers included `containerd` at 97.8%, `dockerd` at 88.4%, and the stable `/usr/bin/scribe-client` at 83.0%; no `rustc` build was active. The rig staged only the isolated `scribe-dev` identity, the pointer was parked at `(0,0)` after the run, and `/proc/13871/exe` plus `/proc/687754/exe` remained `/usr/bin/scribe-server` and `/usr/bin/scribe-client`.

The old control's idle-gap accounting alone cannot measure pulse-only work: [[crates/scribe-common/src/perf_probe.rs#missed_frames]] scores gaps longer than 250 ms as idle. New content/row/overlay counters distinguish preparation from root frames, but they do not change that legacy FPS estimator into compositor timing.

 runs after any layout change: each pane's rect yields a cell count, which is reshaped locally through  and announced to the server as `Resize` followed by `RequestSnapshot` — the client owns no PTY and never reflows locally, so the authoritative grid has to come back from the server. Unchanged panes are skipped, so a redraw storm never becomes a `RequestSnapshot` storm.

The cell count divides real pixels by the live cell box, which is why the viewport above is measured rather than derived from the font: a rect stated in the font's own cells moves its numerator and denominator together, so every font size yields the same `cols`x`rows` and a zoom step would leave the freed pixels dead while telling the server nothing new.  closes the other half of that loop — it compares the measured area against the last published size and republishes exactly once when a window resize or a chrome band moved the grid's boundaries.

What arms that comparison is , the invisible canvas that measures the band. The rect is written during *prepaint*, after the render that built the canvas has already run, so the single repaint a window resize buys still reads the pre-resize area and — with nothing scheduling another frame — the panes would be re-laid on screen while every PTY kept its old size. The measuring write therefore reports whether the rect moved () and defers a call back into `sync_grid_geometry` when it did, which keeps the publish on the view rather than mid-paint while guaranteeing it sees a measured area. Gating on a *moved* rect is what keeps it a single republish instead of a per-frame `Resize` storm.

Because the terminal-navigation surfaces () all act on the live `Term`, they reach it through  rather than a window-wide terminal: scrollback, vi/copy mode, the split-scroll pin, the jump chip and smart selection all resolve against the pane the user is in. `SessionFocus` names that pane's session by construction: UI focus moves write it directly, a reader-side exit refocus is posted only when the attached session exited and is settled by the reconcile pass, and a last-tab region collapse settles it onto the shell's surviving focused pane. For the same reason only the focused pane publishes its painted  and its find-match spans; a background pane paints its own untouched grid.

### GPUI URL Detection Port

The GPUI rebuild ports the URL and OSC 8 scanner into the `lib` target so hover, Ctrl-highlight, and open affordances reuse the same  logic byte-for-byte across the cutover.

 is a verbatim port of the winit  onto Zed's Alacritty fork: the same scheme list (https/http/ftp/file/mailto/ssh/telnet), `WRAPLINE` join, trailing-punctuation stripping, per-row  geometry, hard-break continuation (), and OSC 8 precedence with `id=` reconnection and the 2048-byte URI cap (). The grid cell readers are the ones `selection` defines ([[crates/scribe-client/src/selection.rs#read_cell_char]], [[crates/scribe-client/src/selection.rs#read_cell_flags]]), shared with split-scroll and smart selection; smart selection also delimits a wrapped line with selection's [[crates/scribe-client/src/selection.rs#logical_line_at]].

Activation is ported alongside detection:  (with the `:N` line-number suffix and `code --goto` fallback), , and the disallowed-scheme gate hook (, ). The live view resolves bare OSC 8 hover immediately into the status-bar preview while Ctrl keeps its click-arming affordance; regular URL and path text never gets a bare-hover preview.

### GPUI IME Composition

The GPUI rebuild ports the winit  preedit semantics onto GPUI's IME plumbing so composition anchors on an absolute scrollback row with an underline overlay.

IME needs a real compositor, so it is covered by an ibus-driven E2E and a manual parity procedure rather than a `#[gpui::test]`.

 is the verbatim data port (redacted-`Debug` composition text, optional caret hint, absolute start row + column).  is a GPUI-free state machine mirroring the winit `WindowEvent::Ime` arm: a non-empty `mark` arms/updates the composition anchored at the last `set_anchor` cell, an empty `mark` clears it, and `commit` clears and returns the committed text. The in-flight anchor stays fixed while a later `set_anchor` only affects the next composition.

 wraps the machine in a `gpui::Entity` and implements `gpui::EntityInputHandler`: GPUI routes marked (composing) text through `replace_and_mark_text_in_range` and committed text through `replace_text_in_range`, which re-emits  `Commit` so the view sends it through the normal `KeyInput` path. The terminal owns no editable document, so `selected_text_range` reports an empty selection at the composition point — X11 candidate placement asks for a selection before it will honour a rect, and `None` parks the popup at the window origin.

#### Registering the Handler

The platform only accepts an input handler *during paint* and only for the frame it is registered on, so the window has to re-offer it every frame or the OS has nowhere to deliver marked and committed text.

 creates the one `Ime` entity per window and subscribes to its commits;  refreshes the composition anchor from the focused pane's  and packs the frame's . Only the focused pane receives it, because a window holds exactly one input handler.  then calls `Window::handle_input` from inside the grid's paint pass with the *cursor cell's* rect rather than the whole grid's, which is what makes the OS candidate list hang under the composition point.

Registering a handler changes what GPUI does with ordinary keys: an un-stopped `KeyDown` is followed by `replace_text_in_range(key_char)`, the "insert the typed character into the focused text field" behaviour an editor wants. A terminal has already encoded that keystroke itself, so the root key listener calls `stop_propagation` on every `KeyDown` — without it every printable character is typed twice and keys consumed by vi mode or a binding leak to the PTY as well. A real input method is unaffected: composed text arrives through the platform's own commit callback, which propagation does not gate.

A composition is retired by  on focus loss and on any keystroke that reached the byte encoder. The latter is load-bearing for GPUI's xkb-compose path, which marks a dead key as preedit and then delivers the composed character as an ordinary `KeyDown` without ever retracting the mark.

#### Preedit Overlay Geometry

 recomputes the  each frame from the anchor and the live , returning `None` while scrolled into scrollback so the underline never renders at the wrong visual row.

The absolute  `start_row` minus `viewport_top_abs_row` resolves the on-screen line, so terminal scroll keeps the underline pinned to the originating line; a row above or below the visible window, a non-zero `display_offset`, or an anchor column past the right edge all yield `None`. The paint pass hands it the live rows only ([[crates/scribe-client/src/terminal.rs#CursorPlacement]] `live`): the whole viewport at the live bottom, the pinned rows while split-scroll is up, and nothing while plain scrollback hides the live screen. A composition is therefore drawn on the pinned cursor row while the rows above are scrolled.  sizes the underline via `unicode_width` advances (wide CJK glyphs reserve two cells, zero-width marks ride the base glyph, a leading combining mark is skipped), matching the renderer's styled-run accumulator.

 draws the resolved overlay in the legacy renderer's three layers — an opaque backdrop that hides the cells underneath (opaque even under a translucent window, or they would read through the glyphs), the composition glyphs at their natural advances, and a foreground rule marking the text unconfirmed. The grid itself is never mutated, so cancelling a composition leaves the pane exactly as it was.  trims the text to the cells left on its row against the same `unicode_width` budget, so backdrop and underline are exactly as wide as the glyphs the shaper lays down.

#### A composition follows its row through evictions

A composition is anchored on an absolute row, which drops by one for every row the full ring evicts while it is held.

The machine settles against the focused grid's eviction count: the first count and a count from another grid only set the baseline, an older count is ignored, and a composition whose row was itself evicted is dropped. The paint pass applies it before it re-anchors, so a composition held while five rows scroll through a full ring is found five rows higher.

#### IME Parity Procedure

IME depends on a live input-method engine. `tests/e2e/visual/ime-preedit.sh` () drives a real one in the container; the manual procedure below covers the display-server and interaction axes the rig cannot reach.

1. **X11 + ibus/fcitx**: start an IME engine (`ibus-daemon -drx` or `fcitx5`), select a CJK input method, run `scribe-client` under X11, focus a pane, and type a multi-key composition (e.g. Japanese `nihongo`). Verify the underlined preedit appears at the cursor cell, updates in place as keys arrive, the OS candidate window anchors under the composition, Enter commits the selected text to the PTY (preedit clears the same frame the echo lands), and Escape cancels with no bytes sent.
2. **Wayland**: repeat under a Wayland compositor with `text-input-v3` (e.g. GNOME/Mutter or Sway with `fcitx5`), confirming identical compose/commit/cancel behaviour and candidate placement.
3. **Scrollback anchor**: begin a composition, scroll the viewport up into scrollback, and confirm the preedit overlay disappears while scrolled and reappears pinned to the originating line on return to the bottom.
4. **Focus loss**: switch window focus mid-composition and confirm the preedit retires immediately with no committed bytes.

### Bracketed Paste Gate

The GPUI rebuild ports the winit  spec-011 gate so a risky paste is parked behind a confirmation before any byte reaches the PTY. The pure classifier and the entity gate are covered by `#[gpui::test]`.

 is the byte-for-byte classifier port: it returns  iff the content has a line break (`\n`/`\r`) or a non-tab control/escape character.  is a `gpui::Entity` whose `request` emits  `Confirm` (and parks a ) only when the `terminal.paste_confirmation` config is on, the focused pane has NOT enabled bracketed paste, and the content classifies as risky; otherwise it emits `Send`. The enabled and bracketed checks short-circuit before classification so the common path adds no work.

[[crates/scribe-client/src/main.rs#TerminalView#request_paste_into]] tries to read the target pane's live bracketed-paste mode. While the parser holds the stream lock, the gate treats that mode as off. A stale published bit must not bypass confirmation. Confirm sends the parked bytes and cancel discards them. Every paste, keyboard, menu, primary selection or tab mirror, resolves its session once, before that mode is read. The session is parked with the bytes ([[crates/scribe-client/src/paste.rs#ParkedPaste]]) and carried on `Send`, so neither another paste nor a focus move while the dialog is open can redirect the confirmed text.

[[crates/scribe-client/src/main.rs#TerminalView#deliver_paste]] sends only while the window still has that session attached, holding the attached set across the enqueue so an exit cannot slip in between. A session that exited or was closed meanwhile drops the paste. Older servers get the paste in chunks, and each chunk checks again.

### Bell Routing

The GPUI rebuild ports the winit `handle_bell_event` suppression gate onto an entity that routes a terminal bell to a per-tab attention badge plus the system bell, wired end to end from the live IPC reader to the window's attention request.

 is a `gpui::Entity` tracking window focus, the focused session, and whether an update is in progress. `on_bell` records an attention badge and emits  `Signal` (the view rings the OS bell / requests window attention) only when the bell targets a session other than the focused foreground pane — or the window is unfocused — and no update is in progress; a bell to the already-focused foreground pane is suppressed, exactly like the winit client. `focus_session` retires that session's badge.

The gate cannot run on the IPC reader thread: it is a GPUI entity and the action it authorises is a window-level call.  therefore only records which session belled, onto a queue shared with the foreground, and bumps the redraw generation.  drains that queue on the window-lifecycle tick, refreshing the gate's three inputs from where they actually live first — the focused pane from the shared `SessionFocus`, the in-flight update from the shared  (the winit client read `update_available.is_none()` at the same point), and window focus from . A queued bell is therefore judged against the focus state it is delivered under, not the one it arrived under.

 subscribes the view to the controller *in* the window, so a `Signal` arrives with the `Window` that  needs: it calls `Window::request_attention`, GPUI's equivalent of the winit client's `request_user_attention(Informational)`. On X11 that sets the `WM_HINTS` urgency flag, which is what makes the routed bell observable from outside the process — see .

### GPUI Terminal Selection Port

The GPUI rebuild ports the winit client's terminal interaction state — mouse selection, smart selection, vi/copy mode, and regex search — into the `lib` target so the paint path and clipboard reuse the same logic across the cutover.

 is a port of the winit  onto Zed's Alacritty fork.  carries a  (cell/word/line) and normalizes endpoints for hit-testing ().  walks the grid trimming trailing spaces and joins `WRAPLINE`-continued rows without a newline;  and  follow the same wrap flags across screen rows, and  maps pointer pixels to absolute grid lines.  drives an interactive drag: the `start_cell`/`start_word`/`start_line` gestures set the granularity, `drag_to` extends by that granularity, and  yields the selected text for copy-on-select.

 ports the winit smart-selection matcher: it compiles the configured regex rules, matches the logical line under the cursor (), ranks candidates by precision then length, and resolves iTerm2 action parameters — legacy `\0`..`\9` captures plus interpolated `\(matches[N])`/`\(path)` forms — via .

 cribs Zed's regex search: it collects every match across scrollback and the viewport through the fork's `RegexIter` and cycles a highlighted match forward () and backward () with wraparound — the matcher for a locally-owned `Term`, which the live find surface in  does not use because this client's scrollback lives on the server.  wraps the fork's built-in vi mode — , , and  — so keyboard copy-mode navigation shares the selection coordinate space.

### GPUI Platform Integrations Port

OS-integration surfaces the GPUI client owns beyond the terminal grid: local server lifecycle, window geometry persistence, the X11 focus guard, and drag-drop path insertion — each a faithful port of the winit helper with a GPUI-native entry point.

 connects to the frozen local IPC socket, starting the platform user service and waiting for it to accept.  flags a connected server whose binary drifted. Linux uses systemd; macOS uses bundled `SMAppService` LaunchAgents and reserves destructive recovery for an explicitly approved helper.

 persists one  per window under `$XDG_STATE_HOME/scribe/windows/<id>.toml`.  is the first-launch geometry-compat step: geometry saved by the OS-decorated old client would restore mis-inset under the new custom titlebar, so it clamps the size and grows a non-maximized window's height by  once, recording `titlebar_normalized` so it never runs twice.

 polls `_NET_ACTIVE_WINDOW` and suppresses keystrokes while a compositor overlay obscures the window, reading GPUI's Xcb/Xlib window id via  (per the XID capability spike); non-X11 backends yield no id and leave the guard off. Its suppression timing lives in the pure  so it is testable without a display server.

The module remains available on non-Linux targets with an inert guard API, so the platform-agnostic window lifecycle compiles unchanged while X11 dependencies and behavior remain Linux-only.

 starts the guard from the live window-open path:  hands it the real `Window`, which is the first point an Xcb window id exists. Three call sites keep it honest —  refreshes it every  so an overlay opening while the user is idle is noticed before their next keystroke (the GPUI client has no winit-style event-loop tick to piggyback on),  clears the reactivation debounce on a genuine activation because compositor overlays never send one, and  is the first gate on the key path — ahead of the overlay router, the bindings, and the PTY encoder — so a key aimed at the overlay lands nowhere in the client. Every dropped keystroke is logged, since silently vanishing input is precisely this guard's failure mode.

The poll has one active-only lifecycle repair: when `_NET_ACTIVE_WINDOW` positively names this XID while `WindowLifecycle` still says blurred, it sends `true` through the same activation update and deduplicated `FocusChanged` path as GPUI's callback. Inactive or failed EWMH reads never synthesize blur; they remain input-suppression signals, preserving compositor-overlay behavior while repairing callbacks GPUI misses during immediate alternate-screen restore.

 quotes a dropped file path for the focused pane's shell via  (POSIX, fish, PowerShell, or nushell) and appends a trailing space; per FR-013 it bypasses the paste-confirmation gate because the path is already quoted.

### Server Lifecycle Wiring

The running client reaches the lifecycle port:  opens its one local connection through  rather than a bare `UnixStream::connect`, so a client launched with no server running starts one instead of failing the window.

After the first authoritative `SessionList`, a genuinely fresh window with no sessions requests one login shell through `CreateSession`. The one-shot is disabled for cold-restart replay and existing-window claims, and a non-empty first list consumes it, so reconnects cannot add surprise tabs. The reader stages the shell's launch binding before enqueueing the request, allowing the foreground restore state to retain the same environment-envelope launch id after `SessionCreated` arrives.

A refused connect is diagnosed before the autostart is attempted.  separates the two cases that look identical at the syscall: no socket file at all means no server has ever run for this user, while a socket file that refuses connections is the residue of a server that died without unlinking it. That sentence is carried into the error the autostart failure returns, so the window-status log line names the stale socket instead of a bare `systemctl` exit code. Window status is log-only: [[crates/scribe-client/src/main.rs#log_window_status]] writes it at WARN and nothing renders it.

Once connected,  holds the server on the far end up against the binary installed beside this client. The peer PID comes from the kernel (`SO_PEERCRED`) through , so it names the process actually serving this connection;  resolves the sibling binary, and the pure  decides. A drift logs a window-status line rather than forcing a restart: a package upgrade or a local rebuild under a live process is worth naming, not worth killing the user's panes over.

Verified against the running app rather than headlessly: see .

### Drag-Drop Wiring

A file dropped on the window reaches the pane.  registers `on_drop` for GPUI's `ExternalPaths` on the root element, so the whole window is a drop target.

GPUI lowers a compositor file drop onto an ordinary drag whose payload is that type, which is why the listener goes on the root rather than on the grid — exactly the coverage winit's `DroppedFile` had.

 quotes each path for the focused pane's shell and delivers it. The shell it quotes for is the server's own `shell_name`, recorded per session on  by `SessionCreated` and by the authoritative `SessionList` — deliberately not the tab label, which the server overwrites with the OSC 0/2 terminal title as soon as one arrives. Delivery reuses  so the bytes are chunked to the server's `KeyInput` limit and wrapped in DEC 2004 markers when the application asked for them, but bypasses the spec-011 paste gate per FR-013: the path is machine-generated and already quoted, so there is nothing for a confirmation to protect against.

Verified against the running app rather than headlessly: see .

### GPUI Clipboard and OSC 52 Bridge

The GPUI rebuild ports the host clipboard integration — arboard handle, two-hop OSC 52 bridge, Linux primary selection, AI copy-cleanup — into the `lib` target, unit-tested off any display server.

 speaks to a  trait so the pure logic runs against an in-memory fake in tests while the shipped  backend performs the real I/O: on Linux `ClipboardSelection::Primary` routes through arboard's `GetExtLinux`/`SetExtLinux` primary target, and everywhere else (and Wayland, per spec Assumptions) it collapses onto the system clipboard. Handle creation can fail, so a `None` arboard handle reports  `Unavailable` for every call.

Spec 010's bridge is verbatim from the winit client's `App` methods:  services a `ClipboardBridgeReadRequest` and  wraps its `Result` into the outbound `ClientMessage::ClipboardBridgeReadReply`;  applies the FR-019  first, silently dropping a write on an unfocused window when `focus_gate_writes` is on so a background PTY program cannot hijack the clipboard.  builds the confirmation-overlay `ClipboardPromptResponse`. Middle-click paste reads through , and copy-on-select writes the primary selection through , which runs the  transforms (dedent, blockquote/decoration strip, unwrap) ported byte-for-byte from the winit .

### Clipboard Wiring

The running client reaches all of the above: it announces `clipboard_gating: true` in `Hello`, so the server routes OSC 52 through it instead of taking the headless-deny path, and it answers every frame that comes back.

A remote window is no different: it serves the host's frames from this machine's clipboard, which is how a copy made on the host arrives here ([[server#Sessions#Clipboard Gating#Who a request goes to]]).

Nothing is performed on the IPC reader thread. arboard is a window-thread resource and the FR-019 focus gate can only be judged against a live window, so  folds `ClipboardPromptRequest`, `ClipboardBridgeWrite`, and `ClipboardBridgeReadRequest` into the shared  — parked prompts plus a bounded job queue — and the window-lifecycle tick drains it through . A frame arriving before the capability was negotiated is dropped, exactly as the winit client drops one: without that bit the server should not have sent it. The queue is bounded at  because a PTY program can emit OSC 52 far faster than a 200 ms tick drains. A read that falls off a full queue is answered as unavailable, because its program waits for a reply.
The refusal leaves in the read's turn, ahead of the queue and behind any read the foreground is still performing, because the server takes a reply as the end of every read asked before it.

Prompts wait in arrival order, one per session, since each session's program is held by its own ([[crates/scribe-client/src/clipboard.rs#ClipboardBridge#park_prompt]]). A later prompt replaces only its own session's, and the session's exit drops it. They all end with their connection ([[client#GPUI Dialogs#Prompts end with their connection]]).

The confirmation modal resolves through the same  path every other dialog uses:  correlates the choice back to the parked `request_id` and sends it through , the one seam the two spec-010 client answers leave by. The reply is not optional — the server holds the PTY-side program until the id resolves — so Esc and a backdrop click send a deliberate `DenyOnce` rather than nothing, and an `Always*` choice additionally persists the axis through .

Copy and paste are the user-facing half. A drag over the grid drives  /  at the granularity  classifies (click / double / triple), and the range is projected onto the painted viewport by  and painted by  in the theme's selection colours, under the find-match accent so a match inside a selection still reads as a match. Settling a drag publishes the text to the system clipboard and Linux primary selection when `copy_on_select` is on; the `copy` chord writes the same cleaned text to the system clipboard; typing clears the selection, because the highlighted region describes content the shell is about to overwrite.

Typing is only the input-driven half of that invariant. Selection ranges are absolute grid lines read straight off the live `Term` on every access, so [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#advance_output]] also drops the selection whenever a committed frame actually changes visible state — a full-screen redraw such as a TUI's collapse control, streaming output, `clear`, a vim redraw — because nothing else notices when a redraw overwrites the cells a stale range still points at; left alone, the highlight keeps painting whatever the pane draws over those rows next, and `selection_text()` keeps handing that new text to `copy_on_select` and the `copy` chord instead of what was actually highlighted. [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#begin_selection]] sets a `selection_dragging` guard so a repaint that lands mid-gesture cannot erase the selection a live drag is still building, and [[crates/scribe-client/src/main.rs#TerminalView#end_grid_gesture]] clears that guard for every release over the grid and for a selection released anywhere else, before its own first-refusal chain, because a Shift-drag over a mouse-tracking application can end with the release itself forwarded to the application rather than reaching `finish_selection`. [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#trim_history]] clears the selection outright, rather than shifting it, whenever a trim actually drops rows: alacritty's `Line` addressing has no notion of a row that no longer exists, so a selection anchored above the new history floor would otherwise index straight past the ring buffer's surviving length on the next read. [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#resize]] and the reshape inside an authoritative rebuild clear it outright too, live drag included, because the range is in the old geometry and may end on a column the narrower rows no longer have; [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#flush_parser_sync_timeout]] clears it under the repaint rule. As a backstop [[crates/scribe-client/src/selection.rs#extract_text]] skips rows and columns the grid does not hold instead of indexing them.

Every paste — the chord, a middle click, and the context menu's Paste row — is requested through the spec-011 , so risky content parks behind  and resumes on the exact original bytes when confirmed. Delivery goes through , which splits the payload into frames the server's `KeyInput` limit accepts while keeping a single DEC 2004 marker pair across the whole paste. Between the markers the text is blanked by [[common#Bracketed Paste Text]], as a current server does itself.

Verified against the running app rather than headlessly: see .

### GPUI Notification Dispatcher

The GPUI rebuild ports the desktop notification dispatcher so one thread owns one D-Bus connection and `replaces_id` keeps a single toast per session, with click-to-focus decoupled from any concrete UI runtime.

 runs the Linux  backend on a dedicated thread (non-Linux platforms fall back to a drop sink; the macOS `notify-rust` path is deferred with the rest of the macOS port). It takes a  channel and emits  `FocusSession` on a caller-supplied channel instead of a winit event-loop proxy, so the transport stays runtime-agnostic until the GPUI event bridge lands in a consumer bead.

The `replaces_id` coalescing lives in the pure : it tracks the daemon id both ways so  reuses a session's live toast,  drops a stale reverse mapping when the daemon reallocates, an `ActionInvoked` click routes through , and `NotificationClosed`/session-exit/shutdown clear state via `on_closed`, `take_session`, and `live_ids`.  maps the config  onto the freedesktop `expire_timeout`. The zbus proxy signature keeps the freedesktop-spec argument count, the sole approved `clippy::too_many_arguments` suppression in the crate.

Unlike the winit client, the GPUI client shares its `zbus` build with GPUI's own Linux platform layer — `accesskit_unix` (AT-SPI), `ashpd` (XDG portals), and `oo7` (secret service) all resolve to the same crate version. Cargo unifies features across the whole graph and zbus's `tokio` feature is compile-time exclusive: with it on, every internal `Task::spawn_blocking` routes through `tokio::task::spawn_blocking`, which panics with "there is no reactor running" when polled outside a Tokio runtime. GPUI drives its zbus connections on its own non-Tokio worker threads, so enabling `tokio` crashed those background threads on every client launch. The workspace `zbus` dependency therefore keeps the default async-io backend, where zbus spawns its own internal executor thread and is runtime-agnostic. The dispatcher thread still builds a single-threaded Tokio runtime for its `tokio::select!` loop and `tokio::sync::mpsc` channels, neither of which requires the zbus transport itself to be Tokio-backed.

### Notification Wiring

The running client fires desktop notifications, split between the IPC reader and the foreground exactly as the terminal bell is.

The reader can judge neither focus nor config and owns no dispatcher handle, so  records each AI transition verbatim as an  and the foreground decides on its lifecycle tick.

 is the decision gate, ported from the winit .  fires only on the `Processing → attention` transition, so a session already sitting in an attention state does not re-notify and a replayed `SessionList` does not notify on first sight;  then applies the configured  against a  resolved per drain, so a transition is judged against the focus state it is actually delivered under rather than the one it arrived in.

 drains the queue and  builds the payload: the summary names the workspace and the state (), the body is the pane's most recent prompt, and both come from the shared chrome the status bar already renders so a toast can never describe a pane differently from the window. `AiStateCleared` and session exit both queue a `Cleared` notice, which retires the toast — one that outlives its pane is a click that can only land nowhere — and the exit paths send `NotifReq::Shutdown` through  so a fresh process does not inherit ids it cannot manage.

Click-to-focus closes the loop.  hands the dispatcher an output channel drained by a relay thread that parks the clicked session for the foreground;  routes it through the entity so  consumes the focus-on-activate fallback in the same breath, and the window-bound subscription runs  — selecting the session's tab and raising the window. The fallback exists for services that activate the app without naming the toast:  consumes it, and because both paths take the same token a dispatcher that does report the click never double-switches.

Verified against the running app rather than headlessly: see .

### GPUI Animation System

The GPUI client centralises UI motion policy so every shell transition (tab, focus, overlay) and smooth scroll resolves from one place, with a sanctioned off switch for latency purists and deterministic screenshots.

 resolves the policy from two inputs: the `appearance.animations` config bool (default `true`, added to the frozen , doubling as the reduce-motion user setting) and the `SCRIBE_DISABLE_ANIMATIONS` environment override, which wins when truthy so E2E runs can force motion off. This is the sanctioned exception to the "no new end-user features" Non-Goal, per `specs/016-gpui-client-rebuild/plan.md`.

When motion is enabled,  builds a `gpui::Animation` clamped to the 150 ms `MAX_TRANSITION` budget with an ease-out curve; GPUI's `AnimationElement` re-reads the animation when a new transition starts mid-flight, so transitions stay interruptible. When motion is disabled,  flips GPUI's global `App::set_reduce_motion`, which makes every `with_animation` render its static end state and schedule no frames — the byte-identical-screenshot determinism path. The `scribe-client` binary resolves and applies the policy at startup; the concrete tab/focus/overlay/scroll surfaces that consume `transition` land with the shell beads.

### GPUI Status Bar Port

The GPUI rebuild ports the winit client's window-level status bar so every ambient-state segment survives the cutover, lowered from the legacy quad renderer onto a GPUI flex row.

The legacy  emitted `CellInstance` quads into the terminal grid buffer at hand-placed columns. The rebuild splits layout from paint:  is a pure function turning  into a  of coloured  groups — left (: connection dot, command/env glyphs, 013/015 remote-control and share-presence surfaces, workspace, CWD), a centred update CTA (), and right (: CPU/MEM/NET/GPU sparklines, git branch, session count, tmux, transport, host, clock).  maps that model onto GPUI elements, letting flex-grown centre space keep the CTA centred instead of the legacy column arithmetic. Colours stay in sRGB via  because GPUI does its own linear conversion, unlike the raw-pipeline legacy renderer.

The band's clusters render as "zones": the left context group and each right-side cluster (repository/session metadata, then system stats, then the clock) keep their own spacing container but paint no fill — every cluster sits flat on the band's base background — split at `Span::zone_break` boundaries the model emits in place of the legacy " │ " inter-cluster hairlines, while segments inside one zone separate with a muted middot. Each stat is a chip of `label graph readout`: a semibold label tinted by the stat's identity hue from the theme's ANSI palette (CPU blue, MEM magenta, NET cyan, GPU green), a painted graph, and a readout right-aligned in fixed cells. The graphs are quads, not glyphs. The model emits them as [[crates/scribe-client/src/status_bar.rs#SpanKind]]`::Graph` spans carrying a `Bar` per sample (a `0..=1` level and a colour), and [[crates/scribe-client/src/status_bar.rs#graph_row]] paints each as fixed-width bars rising from a hairline baseline in the hue. The block-glyph run (`▁▂▃`) it replaces was a few pixels of smear at the baseline, shaped by whichever fallback face supplied the glyphs. MEM is a `SpanKind::Gauge` instead: a one-sample bar graph was noise, while a horizontal gauge reads as the fraction it is. A short history left-pads with idle stubs in the dim label colour, so a graph keeps its fixed width from the first sample and a missing sample never reads as a real zero. Bars and readouts band by load: the hue (bars at 72% alpha, so a calm graph sits behind its readout) below 70%, solid ANSI yellow from 70%, ANSI red from 90% — the same warn/danger split the AI context bands default to — so a calm graph stays recognisably its own while a spike in any graph flares in the shared hot colors. Network rates are never banded: there is no "too much" bandwidth. The zone's width is stable by construction (fixed bar counts at any given window width, fixed readout cells in the terminal's monospace font), which retired the earlier worst-case-text pin and single-`StyledText` paint the glyph run had needed. The stable-width metadata cluster sits to the stats zone's left. An actionable update CTA renders as an accent-tinted rounded chipAn actionable update CTA renders as an accent-tinted rounded chip (15% alpha fill, deeper on hover) instead of bare text; progress labels stay inert plain text. The balance button and settings gear share one trailing flat cluster of their own while keeping full-band-height hit targets inside it. [[crates/scribe-client/src/status_bar.rs#StatusBarMetrics]] holds one reference geometry for the 36px default band: 14px text, 12px semibold labels, 16px readouts, 5px bars with 2px gaps in a 22px box, 36px between chips, 20px between zones, 14px edge, 28px controls. A graph's full LENGTH is set by its sample count, never by the band: CPU and GPU carry `CPU_SPARK_WIDTH` (16) bars and each network direction `NET_SPARK_WIDTH` (8), which must match the sampler's history caps; only a narrow window shortens them (below). Every band tall enough to hold the chip renders it at exactly those sizes; only a band shorter than `MIN_FIT_HEIGHT` (24px, the graph box plus its baseline rule under the top border) scales it down, and a band taller than the reference grows it so the extra height is filled rather than padded. Scaling the type with the band instead — the rule this replaced — meant the design existed at exactly one height and every other band, including the common 28px one, got a miniature of it with 11px text and 17px graphs. The trailing controls take that fixed `control` width rather than their glyph advance, so their hit rects are derivable: the E2E scripts that click them (`tests/e2e/visual/settings-entry.sh`, `window-chrome-bands.sh`) compute the offsets from the same numbers, and a unit test pins those two click points inside the rects at both the 8px floor and the default. The band also shapes in the terminal's own font family rather than the generic `monospace`: cosmic-text has no face by that name, so GPUI fell through to its sans-serif fallback stack and painted the bar proportionally with hairline spaces. [[crates/scribe-client/src/status_bar.rs#render]] takes the family and the metrics through `StatusBarGeometry`, and [[crates/scribe-client/src/status_bar.rs#measure_left_budget_cols]] measures the right group — every span at its own size, plus the graphs' painted widths and the zone spacing — in that same face. The band is `whitespace_nowrap`, so nothing folds onto a second line; a squeezed window degrades the right group instead of clipping it. Every render, [[crates/scribe-client/src/status_bar.rs#fit_right_group]] measures the left group, the centred CTA and the trailing controls in the band's own face and hands the right group the width that remains, and [[crates/scribe-client/src/status_bar.rs#fit_right]] fits it in two stages: the longest graphs lose their oldest bar together (CPU and GPU come down to the network graphs' length, then all four shorten in step) until every graph is at the `MIN_SPARK_WIDTH` four-bar floor, and only then do sections drop from the right, one chip or metadata segment at a time (GPU, network, MEM, CPU, then host, session count, branch), until the group fits. Graphs stay at the floor while sections are dropped rather than re-growing into the freed space, so a resize never bounces them. The left group is the only element that yields after that (it is `min_w_0` and clips at its own edge), and the controls cluster is `flex_none`, so the balance button and gear keep their corner at any width. The fitted right group carries over an OSC 8 hover rebuild, and [[crates/scribe-client/src/status_bar.rs#measure_left_budget_cols]] budgets the hover URI against it. The normative mock is `.impeccable/mocks/status-bar-stats.html`, drawn at the real band size in the ayu chrome: the glyph run it replaces, then the shipped chip layout idle and under load.

The sparklines are fed by , which ports the winit CPU/memory/network/GPU sampler's readings and rolling history buffers but samples them off the UI thread — see . The `scribe-client` binary wires the bar into its live view from , driving the connection dot from a shared connected flag, the sparklines from the sampler, and the centred CTA from .

[[crates/scribe-client/src/main.rs#TerminalView#build_status_model]] fills the metadata segments from the attached pane: workspace name, CWD, git branch, the env-degraded `⚠` glyph, the `tmux:` label and the host. A shell-reported remote host takes precedence over the desktop dial address, then `local`. The status bar omits client-machine statistics on remote windows. The workspace id and the session count both come from the tab strip — the only place the attached pane's workspace and the window's live sessions are known — and are resolved before the metadata lock is taken so the two are never held at once. The count is the number of open tabs in this window, matching the legacy client's pane count, not a boolean of whether a pane is attached. The centred update CTA comes from  instead; command status stays `None` until its own bead lands.

### OSC 8 hover previews use the status bar

See [[client#Client#URL Detection#OSC 8 Hover Preview]] for the OSC 8 hover preview behavior.

### Status-Bar Stats Sample Off The UI Thread

The status-bar sampler runs on its own thread and publishes snapshots the UI copies, because the underlying probes are slow enough to dominate startup-to-first-frame if the window waits on them.

The winit client sampled synchronously: `SystemStatsCollector::new()` called `sysinfo`'s `System::new_all()`, which walks every entry in `/proc`. On a busy host (≈1650 processes) that alone cost ~1.4 s, and it ran inside the GPUI view constructor, so the first frame could not paint until it finished — measured startup-to-first-frame was 2.28–3.04 s against the then-current 500 ms budget in `specs/016-gpui-client-rebuild/spec.md`. The old client still pays that cost on every launch: its `load_host_stats` step is ~1.2 s of its 3.4–4.7 s first frame.

Two changes remove it from the critical path.  narrows `sysinfo` to exactly what the bar reads — global CPU usage and RAM totals — so the process table is never enumerated.  then moves all probing onto a named background thread:  owns the `sysinfo` handles and the GPU probe, refreshes on the same 2 s interval, and publishes each result into a shared slot. That also gets the per-sample network and GPU reads (the AMD sysfs poll, or an `nvidia-smi` spawn where sysfs is absent) off the frame path they previously ran on.

 now only adopts the newest published snapshot under an uncontended lock, so it stays cheap enough to call every frame. Construction is non-blocking and returns zeroed stats, so the bar shows empty segments for the few milliseconds before the first background sample lands — a deliberate trade against blocking first paint. Dropping the collector clears the flag the sampler polls every , so the thread exits promptly with its window.

The residual startup cost is no longer in client code, and the client now measures that directly:  times `cx.open_window` and  splits the first-frame span into `gpu_bringup_ms` and `scribe_startup_ms`. Measured on the reference host, first paint lands at 634–780 ms, of which 610–751 ms is wgpu adapter enumeration and driver bring-up inside `cx.open_window` and only 24–29 ms is Scribe's own work. That floor is why the absolute 500 ms budget was retired — see .

## Agent Control Surface Consumers

The CLI is the stable machine-facing consumer, while the GPUI client owns consent, correlated foreground execution, settings, and visible session activity.

### CLI contract and generated discovery

[[crates/scribe-cli/src/main.rs#AgentCommand]] exposes `world`, `siblings`, `read`, `action`, `write`, `capabilities`, and `skill` as one-shot commands over the existing local socket.

Data commands reserve stdout for a versioned JSON envelope: `{"v":1,"ok":true,"data":…}` or `{"v":1,"ok":false,"error":{"code":…,"message":…}}`. Typed server failures exit 1 except `unsupported`; clap/label/environment usage failures exit 2; server-unreachable and unsupported/timeout paths exit 3. Diagnostics go to stderr. The CLI composes `--agent` and optional `--model` into one caller-supplied label capped at 64 characters and parses `SCRIBE_SESSION_ID` only as an optional full UUID orientation value.

`scribe agent capabilities` bypasses capability policy so callers can discover the live modes and surface version before attempting work. `scribe agent siblings` supplies the pane-local one-call path by forwarding the inherited origin session id.

[[crates/scribe-cli/src/main.rs#render_agent_skill]] walks the live clap tree and current `AgentApiConfig`, so generated guidance names every current command and marks each gated command as unavailable, promptable, or allowed with its exact settings key. Claude and Codex setup scripts wrap that output in an ownership-marked `scribe-terminal/SKILL.md`, update atomically only when content changes, and refuse non-regular or foreign files. Packaged startup repair on macOS reruns those scripts when the managed skill is missing, and once for every installed version, which is what delivers a re-rendered skill to an existing install.

The skill's capability per action comes from a name-keyed table in the CLI, and the action names recur in Pi's tool enum and in `docs/agent-api.md`. CLI unit tests parse every `agent action` subcommand and require the table to agree with `AgentCapability::for_action`, the docs table's three columns to match the parsed action, its wire type and its gate, and Pi's list and destructive-action sentence to match too, the documented aliases aside.

Pi receives six typed tools from [[dist/pi-extension.ts#registerAgentTools]] rather than a skill document. Each tool shells to the same CLI with `--agent pi`, `scribe-dev-cli` when [[dist/pi-extension.ts#scribeCli]] finds the pane's helper under `/usr/share/scribe-dev` so devScribe panes reach their own server, returns its JSON text to the model, and rechecks `SCRIBE_SESSION_ID`; outside a Scribe pane the extension registers no handlers/tools or returns an explicit no-op response.

#### Session arguments accept tab references

`read`, `write`, and `action focus-session` parse their session argument as a bare UUID or a pasted `scribe://tab/<uuid>` reference, so a model passes what the user pasted unchanged.

The generated skill ends with a tab-reference section, the Claude and Codex skill descriptions name `scribe://tab/` so a pasted reference loads the skill, and Pi's read tool adds a prompt guideline saying the same. See [[common#Common#Agent Control Contract#Tab references]].

### Consent and policy settings

The GPUI connection advertises `Hello.agent_api = true`, parks `AgentPromptRequest` on the reader thread, and raises a modal on the foreground thread.

[[crates/scribe-client/src/dialog.rs#AgentConsentDialog]] shows the capability, target, and caret-escaped caller label marked “caller-supplied,” plus the warning that Scribe cannot verify the caller. The server-resolved `AgentPromptContext` supplies the rest: a “Requested by” line naming the origin session's title, cwd and task label, and a target line carrying the resolved description instead of the opaque session id. An absent context — an older server, or a caller with no live origin — renders “unknown session” and falls back to the raw target. Deny once is the default focus; Escape and backdrop dismissal deliberately send `DenyOnce`. The four buttons reuse `ClipboardDecision`, so the wire carries allow/deny once and always without a second decision enum.

[[crates/scribe-client/src/main.rs#AgentPromptSlot]] is the reader/foreground handoff: the reader parks the request, the foreground publishes the id it is displaying, and a `ServerMessage::AgentPromptDismiss` reaches either side. A withdrawal drops a still-parked prompt outright and flags a displayed one, which [[crates/scribe-client/src/main.rs#TerminalView#close_withdrawn_agent_prompt]] closes on the next lifecycle tick without sending any decision. Dismissals are broadcast, so an id this window never showed is ignored.

[[crates/scribe-client/src/ipc_bridge.rs#IpcSink#agent_prompt_response]] sends the correlated answer on the ordered writer channel. `AlwaysAllow` and `AlwaysDeny` persist only the prompted capability's `[agent_api]` key through the normal config save path; once-only choices do not write config. The server updates its in-memory mode as soon as the response arrives, and the watcher reload makes the saved value durable.

Settings appends an Agent API page without renumbering existing page identities. It exposes Deny/Prompt/Allow choices for read metadata, read content, ordinary actions, destructive actions, and write input; model, value, apply, TOML round-trip, navigation, and section tests all use the same `agent_api.*` keys.

### Correlated action execution

Agent-dispatched actions run through the same foreground handlers as keyboard, palette, and legacy automation actions, but reserve completion semantics.

`RunActionCorrelated` is admitted into the client's 16-entry foreground action queue only when capacity is available; refusal immediately reports failed instead of evicting older work. Non-session-creating actions report completion after their ordinary handler runs. New tab, AI tab, split, and new-window paths carry an `ActionCompletion` until the resulting `SessionCreated` is known, then report the created session id. Queue refusal and send failure report `Failed` explicitly.

An action the foreground has not run when its connection ends is dropped, on either transport, by [[crates/scribe-client/src/remote_chrome.rs#RemoteChrome#retire_correlated_actions]]. The server fails every outstanding action when the connection that carried it goes away, so the caller may already have retried it. A displaced window does not drain the queue, and a redial used to run the old action on whatever tab was focused by then.

### Session activity indicator

The client mirrors server `AgentActivity` edges into a per-session set and derives tab data from it; it does not invent timers.

The set is part of [[crates/scribe-client/src/main.rs#ConnectionScoped]], so it is emptied before every `Hello`. The server sends edges only and replays none on a new connection. A set carried across a redial therefore kept an indicator lit, until the session exited, for a lease whose clear was sent while the window was away. The cost of emptying it is the opposite, smaller error: an agent still holding its lease across the redial shows no indicator until its next active edge. Closing that needs the server to replay active sessions after `SessionList`.

[[crates/scribe-client/src/titlebar.rs#agent_active_glyph]] renders a leading `◆` in the accent color before the existing AI dot. Both indicators are `flex_none` siblings of the flexed title, so they keep their room and the title truncates around them rather than being budgeted against a fixed column count. The same children are used in the top titlebar and lower split-region tab bars. [[crates/scribe-client/src/titlebar.rs#tab_accessible_label]] appends “agent active” to the AccessKit name.

The visible edge follows the server's lease+dwell state. Duplicate active/inactive frames are no-ops; a changed set bumps the shared redraw generation. Server leases drive the indicator for screen reads, input writes, and correlated actions with a valid same-window origin or explicit focus target.

## GPUI Update Surfaces

The terminal window learns about an available update from the server, renders it as the centred status-bar CTA, and sends the user's decision back — the `UpdateAvailable` / `UpdateProgress` / `TriggerUpdate` / `DismissUpdate` quartet, live.

 holds the latest of each broadcast behind one mutex shared between the IPC reader thread and the GPUI view, mirroring the winit client's `handle_update_available` / `handle_update_progress` pair.  writes it from explicit `UpdateAvailable` and `UpdateProgress` arms through , which bumps the shared redraw generation so the bar repaints;  reads it straight into 's `update_available` / `update_progress`, which is what  lowers into the CTA label. A progress state is deliberately not cleared by a later announcement, matching the winit client.

The CTA is a real control, not a label:  takes an optional  and attaches it only when `center_clickable` is set, so an actionable CTA gets a pointer cursor and an accent hover tint while "Downloading..." / "Update failed" stay inert. A failure shows its reason on hover and in the accessible label. Clicking it runs , which asks  for the modal to raise — the restart-required flow outranks a pending version, exactly as the winit `open_update_dialog` match does.

 resolves the modal's choice. Confirming an install sends  and clears the pending version so the CTA stops offering it, with the server's own `UpdateProgress` taking over the label; declining (the "Later" button, Esc, or a backdrop click, all of which resolve to the safe  action) sends  and clears the whole state, because the server then suppresses re-notification for that version. The restart-required flow's "Continue" spawns [[crates/scribe-client/src/server_lifecycle.rs#spawn_update_restart_helper]], then sends `QuitAll` so every client window flushes its restore snapshot and exits before the helper cold-restarts the server and launches one replacement client.

## GPUI Window Lifecycle

Local windows wait for the server to acknowledge a kill or quit. A remote desktop window instead offers [[client#Dialogs#Close Dialog|Disconnect]], which closes only this attachment. The client also reports focus and polls the window list.

 is the one piece of state the two threads share for this, behind a mutex like the AI, chrome, share and update stores. It holds the window id from `Welcome` (adopted by  alongside the reader's own registry copy), the in-flight , the acknowledged , the controller list projected out of the last `WindowList`, and the focus last reported. Every decision in it is pure, so the request/acknowledge rules are unit-tested without a window; see .

[[crates/scribe-client/src/main.rs#TerminalView#request_window_close]] intercepts the platform close. For a local window the server owns the sessions and has to be told what to do with them. The shell-owned close chord (::`CloseDialog`) raises the same dialog through the same call, so the in-app command and the WM button can never drift apart.  then answers it — "Quit Scribe" sends , "Kill Window" sends  naming the adopted id, and Cancel (which Escape and a backdrop click also resolve to) does nothing. Neither request exits anything: [[crates/scribe-client/src/main.rs#on_window_lifecycle_message]] folds the server's `QuitRequested` or matching `WindowClosed` onto the shared state, and [[crates/scribe-client/src/main.rs#TerminalView#poll_window_lifecycle]] drains it on the GPUI thread. A `WindowClosed` naming a window this client never asked about is ignored, matching the winit client — an unrelated ack must not close a live window.

The two answers are not the same teardown, because one process hosts every window the user opened (see [[crates/scribe-client/src/main.rs#TerminalView#open_new_window]] and [[crates/scribe-client/src/main.rs#TerminalView#open_restored_window]], each of which starts a backend of its own and opens a window on the same app). `QuitRequested` ends the process — the server told every window to go. An acknowledged `CloseWindow` removes only the window that asked, and GPUI ends the process itself once the last one is gone. Quitting on both was the bug: killing one window closed all of them, and merely *closed* the siblings, since nobody had asked the server to destroy their sessions.

The killed window's IPC backend goes with it. The server answers `WindowClosed` and keeps the socket open, so nothing else would ever end that reader: [[crates/scribe-client/src/window_lifecycle.rs#WindowLifecycle#window_closed]] latches the ack — [[crates/scribe-client/src/window_lifecycle.rs#WindowLifecycle#take_exit]] is one-shot and drained by the other thread, so it cannot answer this — and both [[crates/scribe-client/src/main.rs#run_reader]] and [[crates/scribe-client/src/main.rs#supervise_connection]] stop on it. The supervisor is the one that matters: its redial would claim ([[crates/scribe-client/src/main.rs#IpcThread#window_claim]]) a window id the server has already dropped, resurrecting it as a ghost.

Focus reporting has two producers and one chokepoint.  is the focus observer registered on the live window, and the lifecycle tick reconciles pane changes the IPC reader caused (a reattach moves the focused pane with no UI event behind it); both call , where  collapses "is the window active" and "which pane is attached" into one gained/lost pair and drops the report when nothing moved. That pair leaves through , which is how the server knows to relay CSI focus events to PTY applications that enabled DECSET 1004.

[[crates/scribe-client/src/main.rs#TerminalView#poll_window_list]] requests `ListWindows` only in local windows, while `remote.enabled` is set or the [[client#GPUI Overlays#Window Manager|window manager]] is open. The result feeds the owning machine's remote-control summary and the manager's rows. A remote desktop client skips this poll and displays its own route and host instead.

The whole surface is verified against the running app, not headlessly: see .

### Terminal client singleton

A plain local launch focuses the running terminal client and exits before GPUI startup, restore-index claims, server attachment, or session creation.

[[crates/scribe-client/src/main.rs#terminal_singleton_required]] exempts `--restore-child`, `SCRIBE_JOIN_WINDOW`, `SCRIBE_REMOTE_DIAL`, and `SCRIBE_LAN_DIAL`. Special command modes return earlier. A primary binds `client.sock` through [[crates/scribe-client/src/settings/singleton.rs#acquire_terminal]] in the flavor runtime directory documented by [[common#Common#Socket Paths]].

The advisory lock covers only bind-or-connect, preventing launch races without blocking later focus senders. A dead owner's stale socket is removed and rebound. The updater's bare replacement therefore becomes primary after every old client exits.

The owner accepts same-UID `focus` commands and routes them through [[crates/scribe-client/src/main.rs#TerminalFocusBroker]]. Positive owner and authenticated restore-child activation receipts replace one in-memory winner. A reserved sequence keeps receipt order even when child authentication finishes after a newer owner event.

Each eligible restore child starts one [[crates/scribe-client/src/main.rs#start_restore_child_focus]] endpoint after GPUI starts. Every terminal window in that process updates the same `RECENT_TERMINAL_WINDOW`; the endpoint acknowledges activation only after GPUI updates that handle and accepts `activate_window()`.

[[crates/scribe-client/src/main.rs#route_terminal_focus]] uses the existing bounded transport for an external winner. [[crates/scribe-client/src/settings/singleton.rs#connect_with_timeout]] creates a plain Unix socket, then sets `FD_CLOEXEC` and nonblocking mode through portable descriptor operations before connecting; this avoids Linux-only `SOCK_CLOEXEC` and `SOCK_NONBLOCK` creation flags while returning a blocking stream to the framing layer. A missing, stale, timed-out, rejected, or unavailable child is pruned and the owner's recent terminal receives the same handoff. A replacement owner constructs a fresh broker, so external recency resets.

Explicit joins and remote or LAN dial clients neither own the singleton nor publish restore-child recency. The duplicate plain-launch return remains before cold-start resolution, backend attachment, restore claims, GPUI startup, and session creation.

## GPUI Window Chrome Layout

The terminal window is a flex column of chrome bands around one flex-grown grid, and its startup size is derived from that stack rather than hardcoded — so the whole grid and every band land on screen at once.

 stacks, top to bottom: the titlebar, terminal grid, optional prompt strip, and window status bar. Only the grid is flex-grown, so every pixel the chrome takes is a pixel the grid does not get. Transient connection and pane feedback is log-only and is not drawn in the status bar; the tab strip and connection dot show the routine state.

The one exception is feedback with no other surface at all: [[crates/scribe-client/src/main.rs#TerminalView#push_toast]] stacks up to three transient chrome-toned chips at the grid band's bottom-right, and [[crates/scribe-client/src/main.rs#TerminalView#copy_selection]] is its only emitter — nothing else in the window changes when text lands on the clipboard, so "Copied N lines" is the copy chord's sole acknowledgment. A per-toast timer owns removal (motion preferences may change how a toast looks, never whether it leaves), each timer removes only its own id so a newer toast cannot be taken down by an older one's expiry, and one status node announces the newest message while the chips stay decorative. Arrival is the only animated half: a chip fades and slides in over one capped [[crates/scribe-client/src/animation.rs#AnimationSettings#transition]], renders at its end state under reduced motion, and leaves instantly either way. The bar's own surfaces — connection, update, command status — stay where they are; the toast stack must not become a second status bar.

The window used to open at a hardcoded 960x680, which was the painted height of the 36-row grid (36 x 18.9 px) and nothing else. The always-present titlebar and status bar therefore came out of the grid: bottom rows were clipped away, and because each band was flex-*shrinkable* under a flex-grown grid, a shorter window would have squeezed the bands themselves rather than the grid. A redundant 26 px band was later removed rather than reserving permanent space for duplicate status copy.

[[crates/scribe-client/src/window_chrome.rs#tab_bar_height]] is the one effective tab-row formula: `appearance.tab_height + appearance.tab_bar_padding`; [[crates/scribe-client/src/window_chrome.rs#default_window_size]] adds it and `appearance.status_bar_height` to the grid's own extent at the metrics it is *painted* with — the live `GridFont`, not the integer cell size reported to the server, because the painted metrics decide where the last row lands.  resolves font and both chrome metrics from live `[appearance]` config and hands the result to `Bounds::centered`. At shipped defaults the 28 + 8 tab row and 24px status band make the window 1008x741 rather than 960x680.

Two guards keep the derivation honest.  shrinks the request to the primary display, because a `font_size = 72` window taller than the screen would move the status bar off the *desktop* instead of off the window — the same defect one level up. And every chrome band carries `flex_none`, so a user-shrunk window clips the grid — the surface that can afford it — instead of squeezing status surfaces away.

The prompt strip is deliberately excluded from the reserved height: it exists only while the attached pane has prompts, so reserving its rows up front would leave a permanent dead band under the grid. When it appears it takes its rows from the grid and the bands below it stay put. Verified on the running app by .

## GPUI LAN Surface

The feature-014 LAN surface is live in the terminal window: an unknown device's approval prompt is raised and answered, the machine's own LAN environment and peers are probed, and `SCRIBE_LAN_DIAL` reaches a peer over mutual TLS.

 is the one piece of state the IPC reader and the GPUI view share for all of it, behind a mutex like the AI, chrome, share, update and lifecycle stores. It holds the parked approval prompt, the last `LanPeerList`, the  from the last `LanEnv`, and the  of this client's own dial. Its one-line  reports only actionable warnings and errors in the status bar; healthy peer counts stay in the picker.

### Owning side: the approval prompt

The owning server holds an unknown device — revealing nothing — and pushes `LanApprovalRequest` to its own local client, which raises the prompt and answers it.

Every local window is shown the prompt, so the server follows the request's end with `LanApprovalDismiss`, whether another window answered or the hold timed out. [[crates/scribe-client/src/lan.rs#LanChrome#dismiss_approval]] drops a prompt still parked; for one already raised it records the id, and the foreground tick closes that modal without sending a decision, guarded by the request id so a different modal is never torn down. The client advertises `Hello.lan_approval_dismiss` so only builds that can decode the withdrawal receive it.

 builds the ported  and *parks* it rather than rendering it, because a GPUI entity may only be built on the thread that owns the window;  takes it on the same 200 ms lifecycle tick that drains an acknowledged exit and raises it as `::LanApproval`.

Wrapping the ported model in the generic modal is what gives the prompt the backdrop, Tab/Shift+Tab cycling and click activation every other dialog already has, without a second dialog implementation. Two behaviours are deliberate: the answers are told apart by colour, Decline in the destructive red and Approve in a green `Affirm` tone only this prompt uses, with Decline keeping the default focus so Enter on an unexpected prompt admits nothing, and Esc resolves — through  — to an explicit **Decline** that is still sent, because the peer's connection is held open until the `request_id` is answered. A click on the dimmed area outside the box, which dismisses every other modal, does nothing here ([[crates/scribe-client/src/dialog.rs#DialogView#backdrop_click]]): the prompt appears unasked on every window, so the click that merely brings one forward must not refuse the device.  puts that answer on the wire through .

### Startup probe: environment and peers

At startup the client asks its own server what its LAN surface looks like: this device's identity fingerprint and current-network addability, plus the peers discovered on that network.

 runs before the session connection is opened — `GetLanEnv` is a pre-`Hello` first frame answered on its own transient socket, so it has to be a separate connection anyway, and probing first means the window has its LAN summary before the first frame paints.  then folds the reply through the same  the live reader uses and sends  on the session connection, which the server answers only for a local one. Both are gated on `remote.lan.enabled`, exactly as the window-list poll is gated on `remote.enabled`.

### Connecting side: the mutual-TLS dial

With `SCRIBE_LAN_DIAL` set,  reaches a peer over TCP and pinned mutual TLS instead of the local Unix socket, gated by the owning side's device approval.

 fetches this machine's device identity from its co-located server over the local-socket-only `GetLanDialIdentity` — the sealed key is granted only to the binary that created it, so the client must never read the keyring itself — and builds the dialer from the server-owned `LanTls`, which keeps the SPKI-pinning verifier in one place rather than duplicating it client-side.

[[crates/scribe-client/src/lan_dial.rs#LanDialer#connect_to_peer]] gives TCP and TLS five seconds each. A desktop window remembers the server's first TLS device identity in memory and checks it on later dials before sending `LanHello`. This check protects continuity within that window; there is no persistent client-side server pin store.

[[crates/scribe-client/src/remote_connection.rs#await_approval]] allows ten seconds for the preamble. Only `LanApprovalPending` extends the wait, allowing 130 seconds for a decision. No window data crosses the connection before approval. The picker's window probe ([[crates/scribe-client/src/main.rs#probe_picker_windows]]) runs under the same two limits inside its 150-second outer bound; it once had only the outer bound, so a silent peer held the picker for 150 seconds.

A failed dial says whose failure it was ([[crates/scribe-client/src/lan_dial.rs#LanDialErrorKind]]). `Local` means this machine's own server did not answer or supplied no usable device identity, so nothing was sent to the peer. `Unreachable` is a TCP or TLS failure, and `PeerChanged` a different device identity at the address. The picker and the recovery overlay show a local failure as this machine's ([[crates/scribe-client/src/remote.rs#RemoteConnect#on_local_dial_failure]], [[crates/scribe-client/src/remote.rs#ReconnectOverlay#settled_local]]) instead of the "it may be offline" copy, and the picker logs the dial error it used to discard. A window retries a local failure on the same budget as a lost link. The dialer is still rebuilt for every attempt, because the fetched key is never kept.

`LanDialIdentity` carries private key material, so it is never stored in shared state and never logged: 's arm for one arriving out of band on the session connection logs only the presence flag.

The whole surface is verified against the running app, not headlessly: see .

## GPUI Remote Tailnet Surface

The feature-013 tailnet surface is live in the terminal window: Tailscale and its machines are probed, a displaced window freezes under a reclaim banner, `SCRIBE_REMOTE_DIAL` reaches a peer, and automation actions round trip.

[[crates/scribe-client/src/remote_chrome.rs#RemoteChrome]] is the one piece of state the IPC reader and the GPUI view share for all of it, the tailnet twin of [[crates/scribe-client/src/lan.rs#LanChrome]]. It holds the last `RemotePeerList`, the [[crates/scribe-client/src/remote_chrome.rs#RemoteEnvSummary]] from the last `RemoteEnv`, the displaced state, the typed severance reason, and the queue of inbound automation actions. The displaced state and the severance reason describe one connection, so [[crates/scribe-client/src/remote_chrome.rs#RemoteChrome#retire_link]] drops those two before each `Hello`. The automation queue is handled separately, when a connection ends. Correlated actions go on either transport ([[client#Agent Control Surface Consumers#Correlated action execution]]). A remote link drops the plain `RunAction`s too, through [[crates/scribe-client/src/remote_chrome.rs#RemoteChrome#retire_actions]] from `Recovery::retire`, because the foreground does not drain the queue under the recovery overlay and the redial may take hours. A local window keeps its plain ones. A dial this client makes is not kept here: it is the same on both routes and lives in `LanChrome`. Its one-line [[crates/scribe-client/src/remote_chrome.rs#RemoteChrome#status_line]] reports only actionable warnings and errors, which the reader logs as window status; nothing renders it. Healthy peer counts stay in the picker.

### Startup probe: Tailscale and its machines

At startup the client asks its own server whether Tailscale is there and which machines are on its tailnet.

The environment probe runs before the session connection is opened, for the same reason the LAN probe does: `GetRemoteEnv` is a pre-`Hello` first frame answered on its own transient socket ([[crates/scribe-client/src/remote_dial.rs#probe_remote_env]]). The reply is folded through the same handler the live reader uses, and `ListRemotePeers` goes out on the session connection, which the server answers only for a local one. Both are gated on `remote.enabled`, exactly as the window-list poll is. The same pair is re-requested by the command palette's Remote Connect row. The Settings → Remote page reaches `GetRemoteEnv` independently, on its own transient socket.

The probe once also learned the Tailscale account this machine was signed in to, when devices of that account were who could connect.

### Displacement: the frozen reclaim banner

`WindowTakenOver` freezes terminal input. Enter or a click on the frozen backdrop requests control back. A remote window can also open the disconnect dialog without taking control.

[[crates/scribe-client/src/main.rs#TerminalView#handle_displaced_key]] handles this before ordinary shortcuts. Only the disconnect dialog covers the banner; it consumes its own backdrop clicks. Reclaim uses a new handshake as described in [[client#Remote Control#Displaced and Lost Control]].

`RemoteDisconnect` is the peer's best-effort final frame before it closes a link for a policy reason. Recording its typed reason is the only chance the window has to say *why* the connection went away instead of just dying, so it outranks everything else in the logged window-status line.

### Connecting side: the tailnet dial

With `SCRIBE_REMOTE_DIAL` set, the client reaches a peer at its Tailscale address instead of the local Unix socket, by the same mutual TLS and device approval as a peer on the local network ([[client#Remote Control#LAN Dial]]).

[[crates/scribe-client/src/remote_dial.rs#target_from_env]] reads both dial hooks and names the route each stands for. The route sets the default port (46061 for Tailscale, 46062 for the local network), what a failed dial is called on the status bar, and the accepted route's status label ([[crates/scribe-client/src/lan.rs#LanChrome#transport_label]]). [[crates/scribe-client/src/lan.rs#LanChrome#begin_dial]] forgets the previous dial's outcome, so a redial that fails before its handshake no longer reports the route the last dial was accepted over. The local network wins a double-set, as the preferred route to the same machine. Both routes use [[crates/scribe-client/src/main.rs#dial_remote]].

Tailscale had a dial of its own until 2026-12-19: plain TCP and a `RemoteHandshake` preamble, with no identity for this process to present because the owning side asked Tailscale's WhoIs who was calling. That rule admitted nobody on a tagged machine ([[server#Remote Control]]), so the dial went with it.

### GPUI remote connect picker

The local command palette's `Connect to remote machine…` row opens a modal picker for tailnet and LAN devices. In a remote window that row becomes `Disconnect remote window` and names the host.

The picker captures keys before terminal and titlebar controls. Text committed by an input method goes to manual device entry, never to the terminal. Arrow keys and Tab or Shift+Tab move one highlight and scroll it into view. Enter opens that row. Clicking a device or window uses the same checks as Enter. The window list shows workspace names, a short window id, session count and occupancy. The **New window** row sends a fresh id so the server cannot choose a detached window instead. An empty first session list starts one shell on the host, including when the new window is the only participant in a share. Back or Escape drops the probe task, including its approval notifications. A stalled list request times out after ten seconds; the overall limit allows the host's two-minute approval hold.

 resets the transport-free  state, requests both local discovery lists, and  folds the reader-owned snapshots into its peer step.  renders the picker above ordinary overlays. A LAN advertisement with another protocol version remains visible as a disabled row that names both protocol versions and tells the user which machine needs a Scribe update; it never emits a probe, and it does not hide a usable same-name Tailscale route. Selecting a compatible peer by either route builds this machine's identity, completes mutual TLS plus `LanHello` approval, then sends `ListWindows`. Selecting a listed window launches a new client with the chosen dial environment, leaving the local window untouched. The visual E2E proves the overlay paints a discovered peer and sends the probe over real mutual TLS ([[test#Visual E2E Tests#Tailnet remote control]]).

A remote desktop opens at the picker's zoom until the user changes zoom in a remote window. [[crates/scribe-client/src/main.rs#remote_opening_zoom]] prefers the last explicit remote delta (including reset) saved in this client's `remote-zoom` state file. All remote desktops on this client share that preference and rebase it on the local font. The child never restores local sessions or writes the peer's window id into the local restore index.

The picker starts its probes through  on the app-global Tokio bridge, rather than GPUI's foreground executor: TCP timers and sockets therefore always have a Tokio reactor, while every result and LAN approval notice returns through a GPUI task before changing the view. This keeps the handshake asynchronous without letting a network task touch GPUI state.

[[crates/scribe-client/src/lan_dial.rs#LanDialer#connect]] opens the TCP connection with `TCP_NODELAY` (Nagle would coalesce keystrokes into the previous packet) and [[crates/scribe-client/src/lan_dial.rs#handshake]] runs the mandatory preamble. Anything short of acceptance ends the process rather than falling back to the local server. Past the gate the stream is interchangeable with the Unix socket, so both paths converge on the shell's `serve_connection` — which is also where the picker's window claim and its explicit-attach `takeover` ride the ordinary `Hello`. A dial over the local network once claimed as a local connection does, offering the peer one of this machine's own window ids and ignoring the window the picker chose; both routes now carry the picker's claim.

### Automation round trip

`scribe action …` reaches a window as `RunAction`, and a client that cannot run a window mutation itself asks the server to route it.

An inbound `RunAction` is *queued* rather than executed by the reader, because the action it names opens tabs, splits panes and moves focus — all GPUI entities only the window's own thread may touch.  drains the whole queue on the same 200 ms lifecycle tick that raises a LAN approval, marking each action `::Server`.

The outbound half exists for one concrete case: a feature-015 **viewer**. Its keystrokes are already suppressed locally, and the window mutations a layout row would make are refused by the server for a non-controller, so running them locally would fail silently.  routes exactly those rows out as  with `window_id: None` (the server refuses any other id from a registered connection) and the server answers `ActionDispatched` naming the window it reached. Client-local rows — the find overlay, the settings window, a profile switch, tab focus, the update dialog — are never routed: they change this process, not the shared window. `ActionOrigin` closes the loop that would otherwise open, because an action the server delivered is already at the controller.

The whole surface is verified against the running app, not headlessly: see .

## Beads Board CLI Data Source

Workspace Beads boards use installed `bd` JSON commands behind a server-owned stale-while-revalidate cache; Scribe does not bundle a reader or access Dolt directly.

Three channels carry a project root to the client — the session list,
`WorkspaceInfo`, and the `WorkspaceNamed` a CWD change produces — and each one
looked like the whole story on its own. They all park through
[[crates/scribe-client/src/main.rs#park_workspace_info]], which asks for the
board of every entry it parks. This includes a rootless update: the server must
answer `NotDetected` so the client can retire an earlier board. Naming matters
most: a fresh server cannot name a workspace until one of its shells reports a
CWD, which is after the session list. The server first runs store-free
`bd context`, requests `list` in newest-created-first order, then composes its
bounded JSON with `ready` and `blocked` into exact Backlog, Ready, In Progress,
Blocked, and Done queues. Classification precedence is Done, Blocked, In
Progress, Ready, then Backlog, so an issue appears in only one queue. Each lane
preserves the authoritative list order, and its 200-card cap therefore retains
the newest 200 items instead of the highest-priority 200. Priorities stay as
Beads P0-P4 values; blocker IDs, parent-epic names, and each issue's verbatim
`bd` `updated_at` timestamp travel with each item, the last of those left an
empty string when `bd` omitted it. Epic records supply those parent names but
never enter a queue, its total, or its display cap.

See [[protocol#Client Messages#Beads epic graph#Board item age defaults safely]] for why that timestamp stays an opaque string: only the client turns
it into the A2 relative-age column, so a malformed tracker timestamp cannot
make the board unavailable.

One in-memory snapshot is cached per canonical project root for 30 seconds.
The first request returns Loading immediately and refreshes off-thread; later
requests paint last-good state immediately. Only one refresh may run per root,
and failures preserve last-good state. Commands use direct argv, read-only
mode, bounded output, a five-second deadline, and process-group cleanup.

Issue detail never reads that snapshot.
[[crates/scribe-server/src/beads_board.rs#load_issue_detail]] runs
`bd show --json --include-comments --include-dependents` and a fresh
`bd ready --limit 0` in the canonical project root with the same executable
resolution, envelope check, deadline, and cleanup.
[[crates/scribe-server/src/beads_board.rs#parse_issue_detail]] accepts bd's
object, one-element array, and wrapped `issues` payloads. It caps text fields
at 64 KiB, returns the newest 50 comments in newest-first order with an
omitted count, and uses exact ready membership with the board's queue
precedence for the queue and basis fields. A missing issue becomes the typed
empty response documented by
[[protocol#Client Messages#Beads issue detail]]. Parent-epic titles come from
the returned `parent-child` dependency without another command. Other command
or schema failures remain errors.

The correlated response repeats the workspace and issue ids and carries
[[crates/scribe-common/src/protocol/beads.rs#BeadsIssueDetail]] on success: bounded
text, labels, people, lifecycle dates, blockers, dependents, comments, and the
server-selected queue plus its basis. `None` means the issue vanished.

[[crates/scribe-server/src/ipc_server.rs#handle_request_beads_issue_detail]]
admits the request through
[[crates/scribe-server/src/ipc_server.rs#beads_detail_request_root]]. Only the
local `SingleController` owner may read a workspace that belongs to its own
window, and that workspace supplies the project root. Remote, shared,
displaced, and foreign-workspace requests never reach `bd`.

Every command also runs *in* the project root, not only with `-C` pointing at
it: `bd context` resolves the repository through git in its own working
directory, and a packaged server's is `/`, so `-C` alone makes the first call
of each refresh fail. A failing `--json` command reports its reason as
`{"error": …}` on stdout and leaves stderr empty, so the reason — including the
`no beads project found` sentinel that hides the board — is read from whichever
stream carried it.

Server tests execute checked-in, read-only fake `bd` scripts instead of writing
executables at runtime. Resolver permission and layout fixtures use scratch
paths namespaced by process ID and a process-local atomic sequence.

Successful calls force bd's opt-in versioned JSON envelope. Scribe accepts
only schema 1 and rejects any other schema before parsing its payload, so a
CLI format change cannot silently turn a board into an empty snapshot.

Each refresh resolves `bd` through [[crates/scribe-server/src/beads_board.rs#resolve_bd_executable]] to an absolute executable path instead of relying on
the packaged service's minimal PATH. It checks inherited absolute PATH entries,
then common user installs (`~/.local/bin`, mise, Go, and Cargo), Linuxbrew, both
macOS Homebrew prefixes, and system binary directories. A candidate qualifies
only when it is a regular file this user may execute, tested with `access`
rather than the exec bits, so a `bd` owned by someone else cannot shadow a
usable one later in the list. The winning entry is spawned exactly as it was
found and never resolved through its symlinks, because a mise shim is a link to
the mise binary that dispatches on `argv[0]`; canonicalizing it would run mise
with bd's arguments. That same search list, minus the relative PATH entries,
becomes the child's own PATH, so anything `bd` shells out to is looked up the
way `bd` itself was. Resolution is not
cached, and unavailable workspaces retry every 30 seconds, so installing or
upgrading Beads after Scribe takes effect without a Scribe reinstall or restart.
Debian package configuration reports a missing CLI as an advisory because
Beads remains optional; its root-run `-x` test is deliberately looser than the
server's, which re-checks executability for the real user at every refresh.
macOS drag-install has no postinstall hook, so runtime resolution is the
authoritative check there.

### Guarded issue writes

The client turns loaded issue detail into guarded write intents and never treats a draft as persisted tracker state.

[[crates/scribe-client/src/main.rs#on_welcome]] latches
`Welcome.beads_write` through
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#set_write_enabled]]. A
missing bit, a loading panel, or closed detail makes
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#can_write]] false. The
server separately enforces [[server#Server#Beads issue writes#Capability and admission]];
the client bit is not authorization.

[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#queue_write]] copies the
loaded status and assignee into every intent. Its per-workspace and per-issue
fence allows one pending or in-flight write, and refuses a rail or card gesture
while one is unsettled. A committed text edit is never refused: see
[[client#Beads Board CLI Data Source#Guarded issue writes#Edits behind an unfinished write]].
[[crates/scribe-client/src/main.rs#TerminalView#send_beads_issue_write]] is the
single IPC exit. Send failure cancels any card overlay, retains loaded detail,
and paints the same failure notice as a server result. Card-drag paint and its
guarded write queue both derive A2-BD6's native-lane verb matrix from
[[crates/scribe-client/src/beads_board.rs#card_drop_verb]], so a painted accepted
target always has a writable verb.

#### Inline editor and apply matrix

One window-scoped editor owns native text input, field mapping, commit rules, and focus until a draft applies or cancels.

[[crates/scribe-client/src/beads_panel.rs#EditField#verb]] maps title,
description, acceptance, notes, design, spec-id set or clear, labels, and the
comment composer to typed protocol verbs. Single-line Enter applies. Plain
Enter stays text in multiline fields, while modified Enter applies. Switching
fields applies a changed prior draft; clicking the active field preserves it;
Escape cancels without a write.
The [[test#Test Harness#GPUI Beads Inline Editing#Text fields map to typed writes|editor matrix]]
pins those rules without deriving expected verbs from the implementation.

[[crates/scribe-client/src/beads_panel.rs#BeadsEditor]] owns the edit session
and stores one active field's selection and current shaped text layout.
[[crates/scribe-client/src/beads_panel.rs#editable_text]] maps a real
pointer position through GPUI's multiline `StyledText` layout before handing
the shared native input owner the collapsed caret or drag range. Cursor motion,
selection drag, Backspace, and Delete snap to Unicode grapheme boundaries.
Platform UTF-16 replacement and marked ranges retain exact valid character
boundaries, so an IME can replace a combining mark without deleting its base.
Each active draft render refreshes the retained layout used for native point
indexing and range bounds. The same `TextLayout` positions the focused
collapsed caret, while `StyledText` highlights paint selections across literal
and wrapped lines. Overlapping selection and IME ranges are split into combined
runs so marked text keeps its underline inside a selection.

Inactive one-line fields may keep their visual ellipsis, but activation clears
text overflow on the shaped draft so native bounds and pointer indexing cover
the full logical value. A pointer release outside the field maps through that
layout, clamps to the nearest source edge, extends the selection, and ends the
drag.

Every editable field is a tab stop with Enter/Space activation and AccessKit
Click and set-value actions. Description, acceptance, notes, design, and comment keep
their wrapped text rather than passing through a one-line shaping path.
[[crates/scribe-client/src/main.rs#TerminalView#handle_beads_editor_key]] routes
armed keys before overlays, bindings, vi mode, and PTY encoding. Printable
keys stay unstopped so GPUI can deliver text; Enter, Escape, selection, and
editing controls stay on the panel's key route.
[[crates/scribe-client/src/main.rs#TerminalView#ensure_focus]] repairs focus
only when the terminal root's rendered subtree does not structurally contain
the focused element, so an inactive field the editor renders — Tab-focused but
not yet activated — keeps a repaint from restoring terminal focus.

#### Edits behind an unfinished write

Typed text is never dropped silently. An edit committed while its issue cannot take a write waits its turn, and is sent or reported.

[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#queue_edit]] holds such
edits in the order they were made. When the earlier write settles, whatever its
result, the client rereads the issue, and
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#send_queued_edit]] sends
the oldest edit with guards from that reply. The next one waits for the same
steps again. The panel does not have to stay open, and may show another issue by
then. A rail or card gesture on the issue is refused while an edit waits, so a
close cannot overtake it.

An edit that can no longer be sent shows the verb's failure toast: the issue is
closed or gone, its region or project went away, the server stopped accepting
writes, or the reread got no answer within 15 seconds. A failure is never
replaced before it could be read: a toast that takes the place of one still up
holds it, and it is shown again once its workspace's toast is gone. A success
takes down only a toast about its own issue. A draft committed after
its workspace's panel closed fails the same way, because the same issue ID can
name another issue in the project now shown there.

#### Pickers, labels, comments, and status rail

Every visible write control enters the same guarded queue and waits for authoritative detail before repainting persisted values.

[[crates/scribe-client/src/beads_panel.rs#priority_pick_row]] offers P0 through
P4. [[crates/scribe-client/src/beads_panel.rs#type_pick_row]] uses the official
CLI's built-in type list. Labels remain inline text;
[[crates/scribe-client/src/beads_panel.rs#parse_labels]] splits comma or
whitespace input and removes repeats while keeping first-seen order.

[[crates/scribe-client/src/beads_panel.rs#comments]] renders the newest-comment
composer through the same editor. Blank drafts emit nothing. `AddComment`
never inserts a local row; only a matching uncached detail reply repaints the
thread. [[crates/scribe-client/src/beads_panel.rs#status_rail]] lowers open,
in-progress, and closed targets plus native claim and close. An applied close
replaces the issue's panel with an `Issue closed` toast naming the issue, with
an Undo button, and leaves a panel opened on another issue meanwhile alone; Undo before the five-second deadline sends guarded `UndoClose`,
while the exact deadline sends nothing.
The [[test#Test Harness#Visual E2E Tests#Beads card-detail fixtures#Priority type and label editing|picker]],
[[test#Test Harness#Visual E2E Tests#Beads card-detail fixtures#Comment composer authoritative refresh|comment]],
and [[test#Test Harness#Visual E2E Tests#Beads card-detail fixtures#Guarded status and claim intents|rail]]
checks pin typed intents and authoritative repaint.

#### Results, deadlines, and reconnect

Write results resolve an in-flight fence, preserve last-good detail, and request only the reads needed to converge with the tracker.

For a reply carrying a project root, the reader first compares it with
[[crates/scribe-client/src/chrome_metadata.rs#ChromeMetadata#workspace_root]].
A mismatch reports the outcome against the original path in the status bar
and leaves the current panel and card drop alone. Legacy replies without a
root retain workspace and issue matching.

[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#finish_write]] removes the
matching in-flight intent. `Applied` clears an earlier error and requests fresh
detail, except close, which opens undo. `PreconditionFailed` warns that the
issue changed elsewhere and rereads detail. `Failed` retains loaded content and
paints one error toast without rereading detail; a timeout `Failed` is a
warning instead, because its outcome is unknown. The server marks its own write
deadline with the typed [[protocol#Client Messages#Beads issue writes#Typed write timeout|`timed_out` flag]];
[[crates/scribe-client/src/beads_panel.rs#reason_names_a_timeout]] keeps the
older wording match only as the fallback for a server that predates the flag
and for a timeout bd reports in its own stderr. The notice expires after five
seconds or clears early on the next applied result.

Each sent write gets a 15-second client deadline.
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#expire_writes]] and a
server timeout both force a board request plus uncached detail through
[[crates/scribe-client/src/main.rs#TerminalView#poll_beads_writes]]. On
reconnect, [[crates/scribe-client/src/beads_panel.rs#BeadsPanels#reconnected]]
marks unknown outcomes. [[crates/scribe-client/src/beads_panel.rs#BeadsPanels#sync_board]]
uses the first ready snapshot once to release those fences and reread each open
issue; later snapshots cannot replay reconciliation. A reconnect also asks again
for the detail of every open panel, or of the issue it was navigating to,
because an answer still owed by the old connection never arrives.

[[test#Test Harness#Visual E2E Tests#Beads card-detail fixtures#Write timeout convergence]]
and [[test#Test Harness#Visual E2E Tests#Beads card-detail fixtures#Reconnect write reconciliation]]
pin those unknown-outcome paths. The general focus-repair regression is
[[test#Test Harness#GPUI Terminal Viewport#An unclaimed control survives the focus-repair render]].

[[test#Test Harness#GPUI Beads Inline Editing]] pins editor semantics. The
panel state matrix lives under
[[test#Test Harness#Visual E2E Tests#Beads card-detail fixtures]], and
[[test#Test Harness#E2E Functional Tests#Real Beads Board Refresh#Server Beads Issue Writes]]
proves the complete protocol, server, GPUI, and real-`bd` path.

#### Notice toasts

Every write outcome and automatic panel close surfaces as one five-second toast in its own section's top-right corner.

[[crates/scribe-client/src/beads_panel.rs#render_notice]] hangs it from
[[crates/scribe-client/src/beads_panel.rs#notice_slot]]: 8px under the board
and 12px in from the region's right edge. Below the board rather than on it,
because the board's right edge holds the Blocked and Done rail tabs a drop
is aimed at; and the board stays visible while its workspace has a live
notice, so the slot never floats over a vanished strip. The toast is a fixed
340px at text scale 1.0, so its lines wrap at one measure and its controls
never move. A slot narrower than 220px, or with less than 44 scaled pixels
under the board, paints no toast.

[[crates/scribe-client/src/beads_panel.rs#PanelNotice]] holds three rungs
that each take their own line and weight. The message group is set tight: a
13px semibold headline in title ink that says what happened, then 2px under
it one 12px sentence in the queue-name tone that says why or what it means.
The issue it names sits 7px lower as a quieter footnote,
[[crates/scribe-client/src/beads_panel.rs#notice_subject]]: the id in
JetBrains Mono, the terminal's own data face, named explicitly because GPUI
does not resolve a generic `monospace` family, then the panel's `·`
separator and the title truncating in the muted role. Only the sentence
wraps, up to three lines.

The tone is an outline codicon as well as a hue, never colour alone: `pass`
for an applied close, `info` for a classifier placement or a vanished issue
or project, `warning` for a conflict or an unknown timeout outcome, and
`error` for a failed or unsent write. The codicons are VS Code's own family,
already in the embedded Nerd Font, and their line weight sits with the
board's hairlines where a filled disc outweighed the headline and hid its
check. Warning and error toasts take the alert role; the accessible name
reads all three rungs in order. The surface is the detail panel's raised
card with an offset shadow scaled from the approved panel mock, so it lifts
on a dark ground. A close adds a fixed-size outlined Undo button, and every
toast has its own close mark, the panel's `×` one step quieter in the mark
tone. It fades and slides 6px into place through the shared animation
policy; like the window's copy toasts, it leaves without motion.

Resting the pointer on a toast holds it, and letting go leaves it for at
least two more seconds, so an error being read never vanishes from under
the reader. A hold is capped at 30 seconds: a toast whose slot disappears
mid-hover never hears the pointer leave, and without the cap it would stay
alive, and keep its board visible, indefinitely. The hold never stretches
Undo: a close's reopen keeps its own exact five-second deadline, and
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#expire_notices]]
drops the button from a held toast when that deadline passes. A replacement
toast with different words replays the entrance, while an identical one,
such as the server's timeout arriving after the client's deadline already
said the same thing, stays still.

The copy never carries tool output. A failed write's headline names the
user's action from its verb ("Couldn’t save the title"), and
[[crates/scribe-client/src/beads_panel.rs#reason_sentence]] turns bd's reason
into the sentence under it: the server's `bd failed:` framing and a leading
`Error` label go, the first line is sentence-cased and ended, and anything
still shaped like JSON is withheld in favour of "Beads reported an error, so
nothing was saved." That keeps an older server's raw envelope off the screen
too. The verbatim reason goes to the client log instead. A timeout, from
either the client deadline or the server, says the change may still have
saved while convergence reloads it.

An error toast outlives its region, because losing the region is one way to lose
a write. [[crates/scribe-client/src/main.rs#TerminalView#panel_slot]] hangs it in
the focused region once its own is closed, and it never brings a board back.

[[crates/scribe-client/src/main.rs#TerminalView#poll_beads_writes]] expires
toasts on the 200ms window-lifecycle tick and repaints when one goes, so an
idle window takes a toast down on time rather than at its next unrelated
frame. The toast occludes what it covers and swallows its press and the
matching release (scribe-uu2y), except while a card is lifted: that release
belongs to [[crates/scribe-client/src/main.rs#TerminalView#release_board]].
A toast that lands while a panel is open keeps its slot rather than dodging
the panel. In a region narrower than 1264px at text scale 1.0 the centred
panel reaches under it, so the toast covers the panel's top-right corner,
and in narrower regions the panel's close mark too. It stacks above the
panel there:
[[crates/scribe-client/src/beads_panel.rs#PanelLayer]] paints it after the
panel in the same layer, so its occlusion keeps every press on the toast.
Its own close mark clears it, and Esc clears it along with the panel.
[[test#Test Harness#GPUI Client Headless Suites#Beads notice toast placement]]
measures the corner, the controls, both clicks, and a press on the covered
close mark.

### Cached strip painting

Each visible board and each open issue panel is its own GPUI view embedded with `Entity::cached`, so the redraw pump's pulse and PTY frames replay recorded subtrees instead of rebuilding their element trees at up to 60 fps apiece.

The cost this removes was measured, not guessed: while any agent pane is
live, [[crates/scribe-client/src/main.rs#drive_redraws]] notifies the root
view on coalesced state changes and eligible deadlines (visible PTY bursts wake it; between bursts
[[crates/scribe-client/src/main.rs#TerminalView#tick_ai_animation]] keeps the
pulse alive), and the root render used to rebuild every open board's full
element tree on each of those frames. With several agents streaming and
several boards open, that multiplied into a saturated render thread and a
laggy window. [[crates/scribe-client/src/beads_board.rs#BoardStrip]] wraps
one workspace's strip inputs as a view; the root embeds it inside the grid
band through a full-band `absolute().inset_0()` cached style, which keeps
the strip's own rect-positioned root in exactly the coordinate space it
always painted in while giving GPUI the definite bounds caching requires.

A cached view's rendered root is a *layout root*, and that costs one rule:
`Entity::cached` lays the subtree out through gpui's `layout_as_root`, and
taffy's `compute_root_layout` pins a root node's location to the origin, so
an `absolute()` inset on the rendered root is discarded in silence. The
band-positioned board therefore hangs one level below the container
[[crates/scribe-client/src/beads_board.rs#BoardStrip#render]] roots, exactly
as the overlay children hang below the one
[[crates/scribe-client/src/beads_panel.rs#PanelLayer#render]] roots. Rooting
the positioned element directly is what put every region's strip on the grid
band's top-left corner and left a second region blank — and `rect` cannot be
deleted the way the Flow renderer's was, because
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#drag_lane_at]] resolves
card drags against those same band coordinates. The nesting is measured, not
asserted from source, by
[[test#Test Harness#GPUI Client Headless Suites#Cached view placement]].

Invalidation has two edges, and both were already load-bearing conventions.
Interactions inside the strip — wheel scroll, flow hover and activation,
scale steppers, drags, lane and row focus — all call `window.refresh()` at
event time, which bypasses every view cache for that one frame and
re-records the strip with fresh visuals; GPUI's own hover styling notifies
the strip entity directly because the strip is the `current_view` its hitbox
listeners were recorded under, and focus moves force a window refresh from
inside GPUI itself. Everything else — server-pushed snapshots and flow
graphs, board geometry, palette and text-scale changes, focus-handle churn —
reaches the strip only through
[[crates/scribe-client/src/main.rs#TerminalView#sync_strip_view]], which
diffs freshly assembled inputs against the strip's stored copy with
[[crates/scribe-client/src/beads_board.rs#BoardStrip#same_inputs]] and
notifies the entity only on a real change. The diff compares focus handles
by identity and flow-control handlers by `Arc` pointer: the root caches both
across frames precisely so they stay stable, and a rebuilt handle must
repaint the strip anyway to re-record the listeners that capture it. The
resize grip stays an ordinary per-frame element — it is one quad, and its
press geometry must never diverge from the rect the root just computed.
The band's exit controls are diffed only while the strip paints Flow: a
lanes-mode board is handed a fresh throwaway pair every call by
[[crates/scribe-client/src/main.rs#TerminalView#flow_band_for]], and diffing
those would bust the cache on every frame for exactly the boards that
change least.

That diff's verdict, not `cx.notify`, is what busts the cache, and the
distinction is the whole of `scribe-sa1d`. Both sync functions run inside the
root's own render, and GPUI's `WindowInvalidator::invalidate_view` files a
notify raised during a draw against the *next* draw's `dirty_views` while
setting no dirty flag and requesting no frame. Notifying a cached child from
there therefore applies a frame late to a frame nobody asked for: the child
replays its recorded subtree, and only an unrelated repaint ever corrects it.
Refresh-driven interactions self-heal for exactly that reason, which is why
the defect surfaced on the one path with no input behind it — collapsed-lane
hover-grace expiry, where
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#expire_hover]] notifies
the root once from
[[crates/scribe-client/src/main.rs#TerminalView#poll_window_lifecycle]] and
the drawer never repainted away. So the two sync functions return their
verdict and [[crates/scribe-client/src/main.rs#mount_synced_view]] takes the
decision the root already holds: unchanged inputs mount `Entity::cached`,
changed inputs mount the entity live under the identical full-band wrapper,
which rebuilds the subtree in the same frame. Both arms place the child in
the same box — `cached` lays its view out through `layout_as_root` at the
wrapper style's bounds, and a full-band `absolute().inset_0()` div gives the
live arm those same bounds — so nothing about the placement rule above
changes. The steady state the caching exists for is untouched: a frame that
changes no input is still a pure replay. The rule is pinned by
[[test#Test Harness#GPUI Client Headless Suites#Root-synced child invalidation]].

The issue panel gets the same treatment through
[[crates/scribe-client/src/beads_panel.rs#PanelLayer]] and
[[crates/scribe-client/src/main.rs#TerminalView#sync_panel_view]] — including
the mount rule above, which it needed for a hole of its own: a write notice
that times out in
[[crates/scribe-client/src/main.rs#TerminalView#poll_beads_writes]] notifies
only the root and earns exactly one frame, the same no-follow-up shape as
hover-grace expiry. There is one deliberate asymmetry: the live text editor
stays out of
[[crates/scribe-client/src/beads_panel.rs#PanelLayer#same_inputs]] entirely.
Every editor mutation path forces its own uncached frame — text input and
IME through `replace_text_in_range`/`unmark_text`, caret and selection keys
through the router's `Consumed` arm in
[[crates/scribe-client/src/main.rs#TerminalView#handle_beads_editor_key]]
(which gained its `window.refresh()` for exactly this reason), and closing
the editor through the focus move GPUI itself refreshes for — so the diff
carries only the panel's owned data: layer content, notices, geometry,
palette, scale, and the write gate. An entity that is merely *read* during
a cached render does not invalidate that cache when notified, which is why
the refresh convention, not the editor's own `cx.notify`, is the load-bearing
edge here.

Both diffs rest on one rule: paint reads only diffed inputs. Each
`same_inputs` destructures its input struct without `..`, so a new paint
input does not compile until it is compared or explicitly left out. The
panel's unfolded pick row and expanded comments live in the store rather
than in the panel record, so
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#disclosure]] copies
them out as an input too. They used to be read from the store at paint time,
which left one hole: a detail re-read that folds the pick row but changes
nothing else arrives on the reader thread, earns no uncached frame, and
left the row painted open.

### Board interaction and issue detail

Board gestures, detail loading, and read-only panel rendering share the Beads state but do not weaken the guarded write boundary above.

Detected workspaces add a separate connected-bead target without changing the
workspace label's existing click behavior. Hover opens the board over the
terminal; clicking pins the same fixed-height board above the terminal across
that workspace's tabs. A focused pinned board refreshes every 60 seconds;
hidden boards do not poll.

The titlebar and lower-region badges place the shared
[[crates/scribe-client/src/titlebar.rs#beads_graph_icon|connected-node mark]]
before the label. The mark owns board hover and pinning; the label keeps
workspace selection. The Docker visual contract exact-compares foreground
masks so each bar's fill and antialiasing blend cannot affect the assertion.
Its row checks normalize protocol UUIDs to the logger's `ws-` display form.

[[crates/scribe-client/src/beads_board.rs#BeadsBoards#update]] treats
`NotDetected` as workspace loss and clears that workspace's pin, hover expiry,
resize, and card gesture. Neighbouring boards remain untouched. `Unavailable`
keeps the board pinned and retryable because a backend failure does not mean
the workspace stopped being a Beads project.

Everything a board holds per workspace is one
[[crates/scribe-client/src/beads_board.rs#WorkspaceBoard]], and
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#forget_where]] is the
one place it ends, for a closed region and for `NotDetected` alike: the
record, its place in the Flow queues, its parked graph request, and any
resize or card gesture it held. The two endings differ only in what they do
with pins and heights restored from the window record. A closed region keeps
them waiting; a lost project drops them and keeps the `NotDetected` state. The Docker visual contract sends
a rooted `WorkspaceNamed`, requires its request, and checks that a
`NotDetected` reply restores only that region's terminal rows. It then restores
and repins the board before proving the same request and cleanup after a
rootless `WorkspaceNamed`.

`specs/028-beads-board-contract.md` (A2-I1, A2-I2, A2-L1) is normative for A2's
two collapsible queues, Blocked and Done. One state owner,
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#pin_lane]] and
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#unpin_lane]], hold at
most one of the two pinned per workspace; pinning one unpins the other rather
than letting both stay pinned.
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#hover_lane]] reuses the
board's own overlapping-source, 150ms-grace shape
([[crates/scribe-client/src/beads_board.rs#LaneHoverSource]]) for pointer
hover and keyboard focus on a collapsed tab or the drawer it opens, but tracks
only one open drawer per workspace: entering a different queue replaces the
tracked one outright rather than running Blocked and Done independently.
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#close_lane_drawer]] is
Escape's immediate, grace-free close and never touches a pinned lane.
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#collapsed_lane_state]]
resolves the
[[crates/scribe-client/src/beads_board.rs#CollapsedLaneState]]
[[crates/scribe-client/src/beads_board.rs#queue_column]] paints from: pinned
always wins over a simultaneous or stale hover. A queue outside Blocked/Done
is rejected at every entry point,
including [[crates/scribe-client/src/beads_board.rs#BeadsBoards#restore_lane_pins]],
rather than coerced into one that is allowed.
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#restore_lane_pins]] and
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#lane_pinned]] give the
lane pin the board pin's own restart lifetime. The same window record now
carries non-default per-workspace heights through `restore_heights`/`heights`
and the window-wide 0.1 text-scale step through
`restore_text_scale_steps`/`text_scale_steps`; all wait for their named region
where needed, while `update` and
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#retain_regions]] clear
workspace-owned pin/height state on workspace loss and region removal.
A region whose shown tab belongs to another project than the region is filed
under counts as removed for that frame, so a board that lands while a new
region waits for its project is dropped too. So is one that landed before a
frame that adopts two project changes at once. Dropping leaves the board
unknown, never `NotDetected`, which only the server may say, and every frame
[[crates/scribe-client/src/main.rs#TerminalView#request_unknown_boards]] asks
once for each region that has a project and an unknown board. Without that the
region kept a plain dot where its Beads button belongs, because only the button
could have asked.
[[crates/scribe-client/src/beads_board.rs#collapsed_tab]] paints an unpinned
Blocked/Done's count, fading seam, one-glyph-per-line spine (A2-G7), and
`‹` cue; a pinned one paints as an ordinary
[[crates/scribe-client/src/beads_board.rs#ledger_lane]] instead, since
[[crates/scribe-client/src/beads_board_a2.rs#QueueLane]] gives both the same
shape.
[[crates/scribe-client/src/beads_board.rs#tab_interactivity]] carries every
tab's pointer/keyboard wiring: hover calls `hover_lane` with `Tab`, click or
Enter/Space calls `pin_lane`, and `hot` (state `Open`) brightens the
spine/cue and adds the 1px queue-hue inner edge
([[crates/scribe-client/src/beads_board.rs#hot_inner_edge]], A2-C6). The
same grammar reaches
[[crates/scribe-client/src/beads_board.rs#lane_drawer]] -- A2-G8's absolute
overlay, painted after every track in
[[crates/scribe-client/src/beads_board.rs#lanes]] so opening it never
reflows them, `on_hover`ing `Drawer` and `on_click`ing `pin_lane` the same
way the tab does. That drawer `on_hover` also reports `HoverSource::Control`
for the board itself: the drawer `occlude`s, and GPUI's `BlockMouse` makes
every hitbox behind an occluding one report `is_hovered() == false`, so a
hovered board would otherwise read the pointer entering its own drawer as the
pointer leaving the board and take the drawer down mid-transfer. `Control` is
the source for exactly that -- an element inside the board that takes hover
away from it -- where `Board` would be cleared again by `board_shell`'s own
leave in the same pointer move. Beside it sits
[[crates/scribe-client/src/beads_board.rs#unpin_control]], the pinned head's
`×`. All three share one `tab_focus` handle from
[[crates/scribe-client/src/beads_board.rs#LaneCtx]] per queue, cached per
workspace in [[crates/scribe-client/src/beads_focus.rs#BoardFocus]] the same
way the Flow node controls are (a fresh handle every frame would drop
GPUI's Tab-stop registration), so Tab order never gains or loses a stop
across a queue's tab/drawer/pinned paint states. GPUI divs carry no
focus-in/out element callback, so
[[crates/scribe-client/src/beads_focus.rs#BoardFocus#sync]] polls
`is_focused(window)` once per frame -- called from `render`, which already
holds `window` -- and reconciles it into `hover_lane`'s `Focus` source,
A2-I1's keyboard equivalent to hovering the tab.

`BoardFocus` holds every board Tab stop a window keeps across frames: the
collapsed-lane controls, the rows, the Flow band's exit controls and the
Flow nodes. A workspace has an entry exactly while its board is visible and
a Flow half exactly while that board is in Flow, and one `sync` per frame
decides both, builds what is missing, and reports focus into the store.
[[crates/scribe-client/src/main.rs#TerminalView#sync_board_focus]] calls it
after the visible boards are settled and before they are rendered. Escape tries
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#close_any_lane_drawer]]
(every open transient drawer, never a pin) before Flow exit or panel
dismiss. Every click target this adds pairs a mouse-down and mouse-up stop,
the rule scribe-uu2y established so a swallowed press cannot leak an
unmatched release to the terminal; the drawer additionally `occlude`s so a
click on its own chrome cannot also land on the lane row it visually
covers. [[crates/scribe-client/src/beads_board.rs#swallows_release]] drops
that release stop -- and only that one -- while a card is in flight: these
same tabs are drop targets, and the release that lands one belongs to
[[crates/scribe-client/src/main.rs#TerminalView#release_board]] on the grid
band underneath them, which the deeper stop would preempt. Nothing leaks by
it, because that release pairs with a press the dragged row already
swallowed: `release_board` ends the drag, and
[[crates/scribe-client/src/main.rs#TerminalView#forward_mouse_release]] sends
a release only for a press it forwarded.
[[test#Test Harness#GPUI Client Headless Suites#Beads collapsed-lane hover and pin]]
pins every state transition above the paint layer; like
`ledger_lane`/`lane_head`/`ledger_row` beside it, the paint layer itself has
no GPUI window test in this file -- visual and functional proof are
`tests/e2e/visual/beads-board.sh` (scribe-zwtv.13) and
`tests/e2e/func/beads-board.sh` (scribe-zwtv.14).

A2's lanes scroll, and A2-I7 is that axis. The offset is per workspace *and*
per lane in
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#lane_scroll]], live view
state that no window record restores: a queue whose membership the next
snapshot changes has its own offset reset by
[[crates/scribe-client/src/beads_board.rs#WorkspaceBoard#reset_moved_lane_scroll]]
while its neighbours keep theirs, and `NotDetected` or a lost region clears the
workspace's outright. An offset indexes rows, so rows moving under it is
exactly when it stops meaning anything; a 60-second poll that carries only
fresher ages is not, which is why membership rather than the whole snapshot is
the test.
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#scroll_lane_at]] resolves
the wheel through the same [[crates/scribe-client/src/beads_board_a2.rs#queue_at]]
split the drag hit test uses -- so a wheel moves the track it visibly landed
on, drawer bounds included -- and clamps against
[[crates/scribe-client/src/beads_board_a2.rs#lane_scroll_span]], the one
formula the presentation model re-clamps with.
[[crates/scribe-client/src/beads_board.rs#lane_wheel]] is the handler both
surfaces that can receive one install: [[crates/scribe-client/src/beads_board.rs#lanes]]
for the whole rail, since that element covers every track, head, gap and the
floor between them, and [[crates/scribe-client/src/beads_board.rs#lane_drawer]]
for itself, because the drawer `occlude`s and GPUI stops its scroll hit test at
the first occluding hitbox. It calls `stop_propagation` unconditionally and
`window.refresh()` only on travel -- the scribe-uu2y rule, the same split
[[crates/scribe-client/src/beads_board.rs#flow_strip]] makes -- so no wheel over
a lanes-mode strip reaches `scroll_pane` behind it, at either clamp or over a
gap that names no queue at all. Only the vertical delta travels: A2-R1 gives
A2 no horizontal axis, so the sideways half of a swipe is swallowed rather
than handed down to be encoded as one.

[[crates/scribe-client/src/beads_board_a2.rs]] derives what
[[crates/scribe-client/src/beads_board.rs#lanes]] paints from one board
snapshot, `RailState`, board width, height, text scale, the measured
[[crates/scribe-client/src/beads_board_a2.rs#HeadWidths]], and each lane's
`LaneScroll` offset, with zero GPUI types or paint calls so its geometry is a
plain `#[test]` away from a window. It takes lane state and lane scroll as
input from
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#collapsed_lane_state]]
and `lane_scroll` rather than owning a second copy of either.
[[crates/scribe-client/src/beads_board_a2.rs#layout]] gives every queue a
window over its rows rather than the whole queue: the row the clamped offset
lands in, the whole rows after it, and at most two more for the partial rows
each clipped edge exposes. That bound is load-bearing -- `scribe-jfob` filed
unvirtualised 200-row lanes as a perf bug, and a scroll axis is what could
build them again -- and the body's own height stays
[[crates/scribe-client/src/beads_board_a2.rs#visible_row_count]]'s whole rows
(A2-G10). Scrolling is pixel-smooth, so A2-S6's "no clipped partial row is
visible" is held by masking rather than snapping:
[[crates/scribe-client/src/beads_board.rs#lane_body]] hangs the row box above
the body by the offset's sub-row remainder and
[[crates/scribe-client/src/beads_board.rs#lane_edge_fades]] fades whichever
edge is actually cutting a row into the ground beneath it -- the vertical twin
of Flow's own `edge_fades` (A3-G8), on the same present-only-when-clipped
predicate. The layout decides it per edge as
[[crates/scribe-client/src/beads_board_a2.rs#LaneCut]], with a hundredth of a
pixel of slack for accumulated wheel error, so a lane at rest or scrolled
exactly onto a row boundary wears no fade over its whole rows. The `⌄` cue reads a different predicate, `overflow`:
rows remaining below, cut or not, so a resting lane with more rows still shows
it and a lane scrolled to its end stops advertising rows it no longer hides.
The first version drew the bottom fade on `overflow` too, which dimmed the
last whole row of every overflowing lane at rest (scribe-y3x1).
[[crates/scribe-client/src/beads_board_a2.rs#layout]] also hoists a lane's
shared epic to its head via
[[crates/scribe-client/src/beads_board_a2.rs#common_epic]] when every item the
snapshot carries for that queue -- not only the visible slice -- names the
same parent-epic id (A2-S8); a mixed lane keeps per-row epic text instead.
Empty-queue copy is queue-specific, and an empty Ready lane's void copy adds
the blocked-total subordinate hint the mock shows.
[[crates/scribe-client/src/beads_board_a2.rs#rail_widths]] implements the
closed "Narrow-region allocation" decision in `specs/028-beads-board-contract.md`:
the fixed left gutter, right padding, inter-track gaps, and each unpinned rail
tab reserve first; an empty active lane gets only its own legible header
width; the rest splits equally among nonempty Backlog/Ready/In-progress lanes,
with a pinned Blocked or Done lane counted as a fixed share of one such split.
A2-R2's starvation limit is a number of its own,
[[crates/scribe-client/src/beads_board_a2.rs#MIN_SQUEEZED_LANE_W]] times the
text scale: `rail_allocation` turns a requested pin into an effective tab
before a lane that holds work gets narrower than that, because a row's id and
age run together well before the lane's head stops fitting. The persisted
preference stays in `BeadsBoards` and reappears automatically when width or
scale fits. The
renderer and `queue_at` consume that same effective rail, including the
auto-collapsed tab's unpin action and accessible name. An empty lane's header
width is real glyph widths, not an estimate:
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#measure_heads]] shapes
the three uppercase names and one count digit in the fonts
[[crates/scribe-client/src/beads_board.rs#lane_head]] paints, keeps them in the
board store, and never shapes them again: heads paint in fixed fonts at a fixed
size whatever the text scale, and the count's face is monospace, so the model
multiplies the digit by the snapshot's own count. Painting gets the stored
widths through `BeadsBoardRender` and hit testing reads the same field, so the
two cannot disagree. `MIN_BOARD_W` derives
the all-state narrow floor (`44 + 452 + 96 = 592`) from the fixed control
gutter and drawer bounds, not a duplicate breakpoint. Track widths never go
negative and the board root clips its owning region, so A2 gains no horizontal
scroll axis or cross-region paint.
[[crates/scribe-client/src/beads_board_a2.rs#compact_relative_age]] turns
`BeadsBoardItem.updated_at` into the row's compact age without a date
library, parsing `bd`'s RFC3339/ISO-8601 `Z` or signed-numeric-offset
timestamp through a from-scratch civil-calendar day count rather than trusting
a malformed value into a panic.
[[crates/scribe-client/src/beads_board_a2.rs#queue_at]] answers the drag's own
question from those same widths -- which queue a board-relative point is over
-- so hit-testing and painting can never disagree about where a track is.
The module's own `tests::manifest` submodule `include_str!`s the generated
a2a3-contract.json and asserts every geometry and type-size constant still
matches it, the Rust-side consumer that generated contract was built for; a
later bead reading A2 or A3 geometry from Rust should follow the same pattern
instead of re-transcribing mock numbers. The test reads each manifest block
as an open map and requires its key set to equal the keys it checks plus the
keys it lists as deliberately unmirrored, so a value the mock gains fails
`cargo test` until it has a constant or a stated reason not to. `gen-contract.py` grew the drag state's own
numbers -- the ghost box and the lifted row's opacity -- for exactly that
reason, rather than letting them be hand-copied out of the mock.

The [Story 3 drag contract](../specs/024-beads-card-detail.md#story-3--move-a-card-between-queues-by-dragging)
allows Backlog, Ready, and In-progress sources; Blocked and Done never register
the native arm. [[crates/scribe-client/src/beads_board.rs#BeadsBoards#arm_card_drag]]
captures the workspace, source card, lane, and press point in
[[crates/scribe-client/src/beads_board.rs#CardDragState]].
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#start_card_drag]] promotes
it only when Euclidean travel is strictly greater than 2px. A release at or
inside 2px stays a card click.

[[crates/scribe-client/src/beads_board.rs#ledger_row]] registers GPUI's `on_drag`
and builds [[crates/scribe-client/src/beads_board.rs#BeadsCardDragGhost]] in the
native window drag root. GPUI keeps the cursor offset captured on the
threshold-crossing move, so the ghost follows beyond row and lane clipping
without another pointer tracker. The ghost is A2-S4's compact 320x36 card
carrying the row grammar it was lifted from -- the same priority glyph, title,
and indented sub line, scaled with the board's text
([[crates/scribe-client/src/beads_board.rs#CardDragGhost]]) -- and the lifted
row itself dims to `DRAG_SOURCE_OPACITY` where it still sits until the drop
settles. Both numbers, like every other A2 measurement, are mirrored from
`a2a3-contract.json` into [[crates/scribe-client/src/beads_board_a2.rs]] and
asserted against it there.

[[crates/scribe-client/src/beads_board.rs#BeadsBoards#update_card_drag]] stores
the window pointer and the target
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#drag_lane_at]] resolves,
after dropping the report outright unless it came from the board holding the
card: GPUI delivers a drag move to every registered board rather than the one
under the pointer, so a neighbouring region would otherwise resolve the target
against its own rect and win by report order. It resolves
through [[crates/scribe-client/src/beads_board_a2.rs#queue_at]]: the same
[[crates/scribe-client/src/beads_board_a2.rs#rail_widths]] split and A2-G8
drawer bounds the renderer paints from, walked left to right over
[[crates/scribe-client/src/beads_board_a2.rs#RailWidths#tracks]], from the
live presentation. A2's tracks move with occupancy, text scale, and whether
each collapsible queue is a 36px tab, an open drawer, or a pinned lane,
so hit-testing anything but the live presentation would write to a queue the
pointer never landed on. An open drawer owns the pointer inside its own bounds
(it overlays lanes without reflowing them, A2-I1); the left gutter, the
inter-track gaps, the right padding, and everything outside the strip name no
queue at all, while a track is hit over the strip's whole height.

[[crates/scribe-client/src/beads_board.rs#BeadsBoards#expire_hover]] exempts the
source workspace while its card is lifted, and
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#card_drag_paint]] exposes
the lifted row and its target only to that workspace. From the armed press
through release,
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#blocks_pty_mouse]] makes
[[crates/scribe-client/src/main.rs#TerminalView#card_drag_owns_pointer]] consume
terminal press, motion, and release routing.
[[crates/scribe-client/src/main.rs#TerminalView#release_board]] then clears the
gesture even when the pointer leaves the board.

Release passes the completed state through
[[crates/scribe-client/src/beads_board.rs#commit_card_drop]] to
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#queue_card_drop]]. Backlog,
Blocked, the source lane, and no target reject without entering the write
queue. Ready queues guarded `SetStatus { status: "open", clear_defer: true }`,
In progress queues native `Claim`, and Done queues native `CloseIssue` through
the fence in [[client#Client#Beads Board CLI Data Source#Guarded issue writes]].
An applied close reaches
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#finish_write]] and allows
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#undo]] to queue guarded
`UndoClose` for five seconds. At the deadline it writes nothing.

After the queue accepts, release calls
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#apply_card_drop]] to move
the snapshot card and record an overlay with no generation. A matching applied
result gives it a generation through
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#finish_card_drop]];
failure calls [[crates/scribe-client/src/beads_board.rs#BeadsBoards#cancel_card_drop]]
and restores the source lane. The next
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#update]] replaces every
overlay with the authoritative snapshot, including a fence-stale source-lane
result. A third classifier lane returns an outcome through
[[crates/scribe-client/src/main.rs#dispatch_server_message]] and
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#classifier_won]] paints
the five-second notice.

[[test#Test Harness#GPUI Client Headless Suites#Beads card drag tracking]] pins
the state, geometry, and result transitions. The
[[test#Test Harness#E2E Functional Tests#Real Beads Board Refresh#Card drag writes and pointer isolation|real-bd run]]
proves the guarded verbs and PTY boundary, while the
[Docker visual run](../tests/e2e/visual/beads-board.sh) checks the native ghost
within 3px of the pointer offset at each synchronized waypoint.

A2-I6 gives every Backlog/Ready/In-progress row a keyboard equivalent of that
same drag, through the identical guard and write functions rather than a
second path.
[[crates/scribe-client/src/beads_focus.rs#BoardFocus#sync]] keeps one
stable `FocusHandle` per card id those three lanes currently hold --
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#eligible_row_ids]] names
them straight off the snapshot rather than the windowed visible slice, since
an element that gets no Tab stop this frame is simply outside the Tab order
either way -- so Tab order and an armed move's own focus both survive a
repaint. [[crates/scribe-client/src/beads_board.rs#lane_body]] makes a handle a
Tab stop only while its row sits wholly inside the lane body, the layout's
`whole_rows`; the two bleed rows a window builds for pixel-smooth scroll keep
tracking their handles, so focus already held survives a scroll, but Tab never
lands on a row nobody can see (scribe-y3x1). [[crates/scribe-client/src/beads_board.rs#row_key_move]] attaches
that handle's `track_focus`/`tab_stop`/`focus_visible` ring to a draggable row
only, then [[crates/scribe-client/src/beads_board.rs#row_key_handler]] arms
the move on Space through
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#arm_key_move]] -- the
same [[crates/scribe-client/src/beads_board.rs#card_drag_source]] gate a
pointer press already uses, starting the target on the row's own lane, a
reject the same way a pointer drag that has not left its source row is.
Left/Right walk
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#step_key_move]] across
the five named lanes, clamped rather than wrapped at Backlog and Done. Enter
or Space call
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#take_key_move]], which
lowers the armed move to the exact `CardDragState` shape a pointer drop
produces -- its `pointer` field is dead weight neither
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#queue_card_drop]] nor
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#apply_card_drop]] ever
reads -- and hands it to
[[crates/scribe-client/src/beads_board.rs#commit_card_drop]], the one function
a pointer release in
[[crates/scribe-client/src/main.rs#TerminalView#release_board]] also ends in:
the A2-BD6 write matrix, the optimistic overlay, rollback, and five-second
Undo all behave exactly as they do for a pointer drop, because they are the
same call. Escape calls
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#cancel_key_move]] with
no write and restores focus to the row explicitly. While a move is armed the
row's own key handler swallows every key, not only the five above, the same
blanket capture the modal dialog and command palette already use for their
own keys, so no key reaches the PTY while it is armed; stop_propagation on the
focused row's own bubble-phase listener runs ahead of the window root's PTY
encoder, the same mechanism [[crates/scribe-client/src/beads_board.rs#tab_interactivity]]
already relies on for a collapsed tab's Enter/Space.
[[crates/scribe-client/src/beads_board.rs#BeadsBoards#key_move_paint]] is the
keyboard twin of `card_drag_paint`, read by
[[crates/scribe-client/src/beads_board.rs#LaneCtx<'a>#drag_target]] and a row's
own lifted dimming so an armed keyboard move reuses the pointer matrix's
dim/wash treatment wholesale -- but it is deliberately never folded into
`card_drag_paint` itself, because that value alone still gates
[[crates/scribe-client/src/beads_board.rs#swallows_release]], and a keyboard
move must never change whether a mouse release belongs to some other control
(scribe-uu2y).
[[crates/scribe-client/src/beads_board.rs#row_accessible_label]] announces the
armed row's current target lane and whether it is accepted or rejected
through the row's own accessible name, the same name-change mechanism
`tab_accessible_label` already leans on. Arming either gesture clears the
other, so a pointer press and an armed keyboard move are never in flight
together.
[[test#Test Harness#GPUI Client Headless Suites#Beads card drag tracking]]
covers the arm/step/cancel/take state machine and its workspace isolation
beside the pointer drag tests it mirrors.

When `Welcome.beads_detail` is enabled,
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#open]] parks one
workspace-scoped request as soon as a card is clicked.
[[crates/scribe-client/src/beads_panel.rs#panel_geometry]] centers the panel in
its owning terminal workspace region, while the clicked board still supplies
its vertical origin: a 12px workspace inset and a 4px gap below the board. Its
560px target width shrinks with the region but does not open below 400px; height
is the lesser of 70% of the region and the space remaining inside it, with
overflow scrolling internally. The layout carries the live board text scale
from 0.8 through 1.6, and re-centers whenever the owning region changes after a
split or resize.

The loading frame keeps the clicked card's priority, title, and epic over a
placeholder while the detail request is outstanding. Loading and resolved
content share that centered layout, so a reply cannot move the panel sideways.
Opening widens from the source lane into the settled layout over 120ms through
the shared animation policy, but its frame and dismissal backdrop start below
the board, leaving an open Flow strip readable and clickable. Reduced motion
still lands on the identical final frame.
[[crates/scribe-client/src/main.rs#dispatch_server_message]] correlates a reply
through [[crates/scribe-client/src/beads_panel.rs#BeadsPanels#update]] by both
workspace and issue id. Its backdrop, close mark, and Esc all dismiss it. A
missing detail or a later `NotDetected` board closes it and leaves a
five-second [[client#Client#Beads Board CLI Data Source#Guarded issue writes#Notice toasts|notice toast]].
State stays keyed by workspace, so neighbouring regions remain independent.

[[crates/scribe-client/src/main.rs#on_welcome]] latches `beads_detail` before a
card may open. An absent bit leaves the board read-only, and a later disabled
bit clears open panels and their parked requests. This client gate complements
the server's owner, sharing-mode, window-membership, and rooted-workspace gate;
neither side treats the capability bit as authorization by itself.

[[crates/scribe-client/src/beads_panel.rs#render]] renders the panel anatomy from
`.impeccable/mocks/beads-card-detail.html`: a full-bleed identity head, derived
queue row, dependency spine, sparse body fields, newest-first comments,
dependents, and the original status-rail appearance. The identity row keeps a
truncated Spec pointer only; Design is a labeled editable body passage between
Description and Acceptance, so its unbounded tracker value cannot grow the
head. Theme slots supply every colour. The newest collapsed comment gets two
lines and each older collapsed comment gets one; clicking one expands it in
place.
[[crates/scribe-client/src/beads_panel.rs#PanelPresentation#from_detail]] owns
sparse-section presence, upstream and hidden-comment counts; closed details
retain close facts but omit write verbs. Queue words pass through the board
palette's body-text contrast solver before they paint on the card surface.

The identity ID calls
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#copy_issue_id]] and parks
its full, unshortened value for the window's take-once clipboard drain. Hover
reveals the copy glyph without moving the row: the codicon `copy` mark from the
embedded icon face, since the `⧉` it replaced is in neither embedded face and
only painted where some system font happened to cover it. Each dependent on
the UNBLOCKS line calls
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#navigate_to_dependent]].
The source panel remains while the fresh request is in flight; only its
matching reply swaps the card head, body, and queue lane.

Retargeting itself is
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#navigate_to_issue]], and
eligibility belongs to the caller. A dependent is checked against the open
detail's own `dependents` list, but a Flow node click reaches an issue that
detail never listed, so the board's frozen graph is what proves that one
reachable. Both then share the fence: the target is recorded before the
request leaves, and while it is outstanding `update` honours that target's
reply alone. Discarding the rest is the point — the issue on screen has a
request of its own in flight, and painting that late answer would repaint the
pane the reader just navigated away from.

[[test#Test Harness#Visual E2E Tests#Beads card-detail fixtures]] proves the
mock-derived anatomy and lifecycle matrix. The independent
[[test#Test Harness#E2E Functional Tests#Real Beads Board Refresh]] run proves
the same request, response, painted fields, and copied identity against a real
checksum-pinned `bd` repository.

The board takes its structure, sizes, and weights from A2's normative section
of `.impeccable/mocks/beads-board-directions.html`
(`specs/028-beads-board-contract.md`), read through the generated
`.impeccable/mocks/a2a3-contract.json` manifest rather than re-transcribed by
hand, while
[[crates/scribe-client/src/beads_board.rs#BeadsBoardColors#from_theme]] reads
its colours off the live theme, so a board wears whatever palette the terminal
is wearing. Text and hairlines come from the chrome slots the tab bar already
uses, and the queue states take the ANSI colours their meaning implies — ready
cyan, in progress blue, blocked red, done green — which every theme defines.
The palette is rebuilt from both a theme edit and an opacity edit, since those
arrive as separate reload plans. Opacity reaches the strip's own alpha and
stops there, so a translucent board never bleeds its words into the desktop
behind the window.

The mocks' `--mono` roles (ids, priorities, counts, ages, the drawer's pin
hint, the panel's verbs and labels, and Flow's tally, ruler, chips, and agent
line) name JetBrains Mono through `fonts::TERMINAL_FONT_FAMILY`, the face the
client embeds. GPUI's cosmic-text backend matches family names literally and
has no generic `monospace`, so requesting one silently painted the UI sans
(scribe-xdhm). Prose keeps the UI face: the hover tooltip that reveals a card's
full title and the panel's issue type, which the card-detail mock sets as a
plain word beside the monospace id and labels.

The same palette carries the Flow view's slots — wires and their traced and
dimmed states, the band, the progress track, the opened node's fill and
keyline, the count chip and its hairline, the rank ruler's labels, and the
agent line — so the renderer, the hover trace, and the live halo read one
authoritative name each instead of three derivations of the same colour.
`.impeccable/mocks/beads-board-directions.html` lays those surfaces down as
white-alpha overlays, which only mean *lift* on a dark theme; each is
therefore mixed toward whichever end the ground is not, the way a card border
already is, because a fixed white tint paints nothing at all on a pale theme.
Compositing at alpha `a` is the same arithmetic as mixing `a` of the way to a
colour, so the mock's alphas carry over as mix amounts and reproduce its tones
within a level or two. A wire stays structure rather than a mark and keeps the
mock's faint ratio: lifting every wire to the floor a dot clears would make a
dense graph read as a wiring diagram. The two marks that say which run the
reader is on — a traced wire and the cursor's keyline — take the title's own
ink instead, and the chip is the card surface again, since it floats over
wires it has to cut. Only the words are lifted: the ruler's labels and the
agent line clear the body-text floor on both the strip and a card, which is
why the ruler paints brighter here than in the mock. Liveness stays in the
in-progress hue's family rather than taking a hue of its own, carried toward
the title far enough that the agent line cannot be mistaken for the dot it
annotates.

A2 is the ledger defined by `specs/028-beads-board-contract.md`; CURRENT and
standalone A stay reference-only. [[crates/scribe-client/src/beads_board.rs#headband]]
paints one hairline across the strip so five labels group into one row (A2-G3).
Each of the five tracks gets
[[crates/scribe-client/src/beads_board.rs#queue_column]]'s choice of
[[crates/scribe-client/src/beads_board.rs#ledger_lane]] (Backlog, Ready, and
In progress always; Blocked or Done once pinned) or
[[crates/scribe-client/src/beads_board.rs#collapsed_tab]] (an unpinned
Blocked or Done), at exactly the width
[[crates/scribe-client/src/beads_board_a2.rs#rail_widths]] already worked
out — paint code never recomputes a track's share.

A lane's own [[crates/scribe-client/src/beads_board.rs#lane_seam]] is the one
place queue colour still runs a track's width: 2px carrying the hue at the
lane's start and fading to 12% of it, or 34% fading to 9% when the lane is
empty (A2-C5), in place of the wash bands the rail used to lay under every
node. [[crates/scribe-client/src/beads_board.rs#lane_head]] mixes that same
hue 40% toward the title ink for its uppercase label, or 32% toward muted
when the lane is empty (A2-C2); its count is a separate, un-hued ink —
`queue_name` normally, `muted` when the lane holds nothing — because the
label alone now carries the queue's identity, not a coloured dot beside it.

An issue's priority is a plain saturated glyph again, not a badge: `P0`
through `P4` painted directly in `colors.priorities[]`, the row's only
saturated ink (A2-C3). The heat-scale derivation those five colours come from
— red at P0, a mixed amber at P1, yellow at P2, two neutral steps below it,
each rank taking the more saturated of a theme's two matching ANSI slots — is
unchanged. The badge-fill solver that used to sit on top of it is gone with
its last caller: A2's drag ghost carries the row's own glyph too, so nothing
solves a fill tint against a card any more.

A void lane says so in [[crates/scribe-client/src/beads_board.rs#void_copy]]
instead of a dashed card outline: queue-specific headline copy indented to
where a row's title starts, in `quiet` ink; Ready adds its subordinate
blocked-total hint as its own line beneath the headline (A2-S5).
[[crates/scribe-client/src/beads_board.rs#BeadsBoardColors]]'s `quiet` field
is A2's fourth and darkest named text step, one below `muted`, added for a
row's age and a lane's void copy (A2-C1, A2-C4).

Every colour carrying words is then lifted away from the ground it is read on
until it clears WCAG AA, and every dot, chevron, and mark until it clears the
lower ratio a non-text element needs. Reproducing the mock's tones is not the
same as reproducing its legibility: those tones are relative to the mock's own
ground, and a theme whose muted slot or ANSI red sits close to its background
renders blockers and IDs unreadable at the same ratios. There are three grounds
to clear, not one. The strip's and the card's pull opposite ways — the card is
lighter, which is the worse case for a dark theme's pale ink and the better one
for a pale theme's dark ink — so every word is measured on both, one pass each,
the second lifting further only where the first left it short. A chip is the
third: its tint is the ink's own hue laid under those same words, so a colour
that cleared the floor on the board can fail on a chip of itself, and each chip
carries ink lifted against the fill it actually lands on. A colour already
clearing its floor is returned untouched, so a theme with good contrast keeps
its own tones exactly, and the mock's brightness steps are taken between the
floor and the ground rather than below it.

A lane's rows are exactly [[crates/scribe-client/src/beads_board_a2.rs#layout]]'s
own `visible_rows` count, never more:
[[crates/scribe-client/src/beads_board.rs#lane_body]] reserves a fixed box
sized to that whole-row count regardless of how many rows this queue
actually has, so every lane's floor lands on the same line whether it holds
two rows or a full one, and a queue with more than it shows still carries the
board's own overflow chevron
([[crates/scribe-client/src/beads_board.rs#overflow_chevron]], A2-G9,
A2-S6). Because the presentation model already floor-clips to that same count
before a row is ever built,
[[crates/scribe-client/src/beads_board.rs#lane_body]] maps directly over
`QueueLane::rows` with no virtualised list underneath it: a full queue is
capped server-side and the model only ever hands the paint path the handful
of rows a strip can show, so there is nothing left for a `uniform_list` to
defer.

Each 51px row ([[crates/scribe-client/src/beads_board.rs#ledger_row]],
A2-G4) is [[crates/scribe-client/src/beads_board.rs#row_title_line]] over
[[crates/scribe-client/src/beads_board.rs#row_sub_line]], centred as a group
in the row's own height rather than stretched to fill it. The sub line is
three independent slots, not a run-on string: ID left and copyable exactly as
before, age at the row's true centre from
[[crates/scribe-client/src/beads_board_a2.rs#compact_relative_age]], and an
optional epic right with at least a 12px gap from the age (A2-G5) — two equal
flex spacers flanking the fixed-width age is what centres it regardless of
whether the row carries an epic or how long its ID or epic text runs. A lane
whose every visible row shares one epic hoists it once to
[[crates/scribe-client/src/beads_board.rs#lane_head]] instead
([[crates/scribe-client/src/beads_board_a2.rs#common_epic]], A2-S8); the
hoisted and per-row epic both paint in `muted` ink now, the dedicated ANSI
epic hue having moved to being the detail panel's own field alone.

Hover lifts a row's background and replaces its own lower hairline with a
2px lane-hue underline (A2-S7, A2-C5); because
[[crates/scribe-client/src/beads_board.rs#ledger_row]] gives every row but a
lane's last visible one that hairline as its own bottom edge rather than its
neighbour's top one, there is no doubled rule to suppress on the row below a
hover. A drag in flight marks its hovered track's left edge through
[[crates/scribe-client/src/beads_board.rs#drag_target_edge]] and, where the
drop would write, washes the whole track in its queue's hue over that track's
own ground ([[crates/scribe-client/src/beads_board.rs#drag_target_ground]],
A2-C7). [[crates/scribe-client/src/beads_board.rs#CardDragPaint#accepts]]
decides which of the two treatments a track wears — Backlog, Blocked, and the
lane the card was lifted from never write, so they stay muted — reading the
same matrix
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#queue_card_drop]]
writes from.

The strip terminates in [[crates/scribe-client/src/beads_board.rs#floor]], a
3px bar with a centred 34×1px grip (A2-G9) painted where the resize hitbox
[[crates/scribe-client/src/main.rs#TerminalView#render_beads_boards]] already
overlays, so the grip a reader sees and the bar a drag actually grabs cannot
drift apart. The text-size steppers moved off that top-right corner into the
left gutter A2-R1's narrow-region policy already reserves
([[crates/scribe-client/src/beads_board.rs#text_size_controls]], A2-G2):
two borderless glyphs, quiet at rest and lifting to title ink on hover
(A2-C8), rather than two bordered boxes.

[[crates/scribe-client/src/beads_board.rs#ledger_row]] gives the whole
normal row hitbox a zero-delay GPUI tooltip, so its title, metadata, and padding
all reveal the same complete title. The row records its painted bounds and
[[crates/scribe-client/src/beads_board.rs#BeadsCardTooltip]] anchors a
480px-bounded wrapping view immediately above them, centred on the row's own
width (`Anchor::BottomCenter` at the row bounds' horizontal centre) and
clamped inside the viewport. A left-aligned popup over a row far narrower
than its own reveal read as belonging to whichever neighbour it drifted
over instead of the row it was hovering. Its opaque background and ink come
from the live board palette. The native drag
ghost renders separately, and GPUI suppresses the source tooltip while a drag is
active, so lifting a row never creates a second reveal beside the ghost.
The ID drops the project prefix that every row on one board repeats, keeping
the tail after the last `-` — or the whole ID when there is no tail to keep,
half an ID being worse than a long one. The epic name is cut to 24 characters at a
word boundary — space, hyphen, underscore, or slash, so a slug-style name
breaks as readably as a sentence one — and only when that boundary leaves at
least half the budget, one near the start throwing away more than it saves. The
cap was measured against every epic in the Beads projects on one machine: a
median name is one word and 21 characters, so half are untouched while the cap
trims a tail that runs to 72. `colors.epic` — the one ANSI hue no queue or
priority has claimed, which the heat scale moved since taking yellow for P2
would have left the epic and a priority sharing a colour, pulled most of the
way to muted — is now the detail panel's own field alone: a board row's epic,
hoisted or per-row, paints in `muted` instead (A2-C4), one tier brighter than
the row's `quiet` age.

Both are click-to-copy, and both copy in full — the ID with its prefix and the
epic with everything past its cut — even though the row shows each shortened: what
lands on the clipboard is what another tool would be given, and a shortened ID
is not one anything else accepts. A
board is built by a free function with no reach into the window's clipboard
handle, so the click parks the text on the same shared state that already
carries hover and pin intent, and the view lifts it through
[[crates/scribe-client/src/main.rs#TerminalView#flush_beads_outbox]], the one
drain for queued copies, detail and graph requests and tracker writes. It runs
on the next frame, after the strip layout, and on the 200ms window-lifecycle
tick, and the copy goes through the surface every other copy in the client
uses. The drain sends only for regions the view shows and retires nothing:
the tick sees the last frame's regions, so what is queued for a workspace it
does not know stays queued, and only the frame's strip layout, which runs
after reconciling, drops a region's board and panel state. Blockers are not listed: the lane the row sits in
already says the issue is blocked, and the line cost more than it carried. The
board has no
header of its own, so a stale or failed refresh no longer shows a status line
and is visible only in the server log.

A pin outlives the window. The workspaces whose boards are open ride the
window's own geometry record, captured on the same frame as the zoom level and
written on the same debounce, and are read back when the window reopens. A
restored pin names a workspace the layout has not adopted yet, so it waits in a
pending set rather than being pruned by the reconcile that runs before its
region appears, and is handed over once so unpinning it is not undone on the
next frame.

The text-size setting steps in tenths between 0.8 and 1.6 of the designed
size, one per window rather than per board, and lives only as long as the
window. The strip's outer height never moves with it — a pinned board
reserved exactly that much from its region — so larger text takes its space
from the row count [[crates/scribe-client/src/beads_board_a2.rs#visible_row_count]]
fits and the terminal below is untouched.

The one thing that does move that outer height is a drag of the board's bottom
bar, which is a resize grip: a pinned board's whole divider band below it, or a
hovered board's divider tolerance of four pixels either side.
Height is per workspace, not per window like the text size, because the strip a
pinned board holds comes out of that region's terminal and no other's. The
gesture is resolved by the grid's own press chain
([[crates/scribe-client/src/main.rs#TerminalView#press_board_edge]]) rather than
by a listener inside the board, so a press on the bar is consumed the way a
divider press is: the pane under an unpinned board never sees it, and a
mouse-reporting application below is not handed the press that started a chrome
gesture. The drag is carried as a delta from where the bar was grabbed, so a
pointer that outruns a frame still resolves to the height the gesture asked for.
It stops at a strip that still shows one issue row under a lane head, and at a
region with three lines of terminal left — growing past that is what the user
asked for right up until the terminal disappears, and there is no gesture that
would bring it back. Nothing else has to be told: the strip a pinned board
reserves is read off this state every frame, so the next paint republishes that
region's PTY rows. Dragging the bar of a board only hovered open holds it open
for the gesture, which otherwise ends when the pointer leaves the board it is
resizing. Heights live as long as the window, and a region that leaves takes its
own with it, so the next workspace to hold that region opens at the designed
size.

Hover is tracked per source — the bead, the board, and a control inside it —
because they overlap and report out of order: a button takes the hover away
from the board, which then reports a leave it never had. The board starts
closing only once every source is gone, and a grace period covers the gap the
pointer crosses on its way from the bead.

Both modes paint inside their own workspace's region, at the strip
[[crates/scribe-client/src/pane_shell.rs#PaneShell#board_rect]] cuts from the
top of that region's content — never as a window-wide band, which in a window
showing two regions side by side would cover the terminal it does not describe.
A pinned board's strip is a second region reservation stacked on the in-region
tab bar's, so only that region's panes and published PTY rows give up the
space.

A pinned board is the top card of its region's pane surface, not a band laid
across it. [[crates/scribe-client/src/pane_shell.rs#PaneShell#pinned_board_card]]
insets it by a pane card's margin on its sides and top, and the strip the
region reserves is that margin plus the board, so the stored height stays the
board's own and the board's bottom sits one card margin above the panes. The
grid then joins the three pieces into one outlined surface
([[crates/scribe-client/src/main.rs#OpenTabSurfaces#paint]]): the board wears
its open tab's edge on its top and sides with a pane card's rounded top
corners, the tab bridges into the board's ground rather than into a pane, and
the gap below the board is filled with the board's floor band
([[crates/scribe-client/src/main.rs#board_divider_rect]]), covering the panes'
top border and carrying only the side outline down. The accent therefore runs
around the board and terminal together, while the line between them is the
neutral floor-and-gap band, so board and terminal stay easy to tell apart. One
1px rule in a lighter shade of the open tab's edge colour (mixed 35% toward
white) runs the band's full width through its centre row ([[crates/scribe-client/src/main.rs#board_divider_line]]), so the
band reads as the board's edge rather than one more row of terminal text.
That band is also the resize handle: a pinned board drops its own bottom
hairline and floor grip, and
[[crates/scribe-client/src/main.rs#board_grip]] centres a 36×3px rounded pill
on the whole band, over that rule, lit to the board's muted text tone while the band is
hovered or the board is being dragged. The whole band grabs
([[crates/scribe-client/src/main.rs#board_grab_span]]); a hovered-open board
keeps its floor grip and the divider tolerance either side of its edge. A
board only hovered open still floats full width with its lift shadow, and the
grid paints no join for its region.

Boards are per region in state as well as in geometry: hover, pin, and snapshot
are all keyed by workspace, so every region opens, pins, and closes its own
board without touching another's. A window can show several boards at once —
two pinned and a third hovered beside them — and each pinned one polls and
reserves for itself. Focus is not an input to any of it, so a pinned board
stays open while the user works in another region. State for a workspace the
window no longer shows a region for is dropped by reconciling against the live
layout, not by hooking every path that can close a region.

Queries tolerate all three shapes `bd --json` answers with: `list`'s object,
the bare arrays `ready` and `blocked` return, and the `{"data": …}` envelope bd
announces as v2.0's default, so a Beads upgrade cannot silently turn every
board into a parse error.

A refresh that fails is logged server-side, because a workspace that never
paints a board is otherwise indistinguishable from one that has no Beads
project. Only a change in the reason is logged: a broken workspace retries
every thirty seconds and would otherwise bury the log in repeats.

The Docker visual contract injects a deterministic snapshot through the real
MessagePack reader and captures both interaction modes in
`tests/e2e/visual/beads-board.sh`. It requires the board and every bare lane
ground to sample identical to the tab bar's chrome slot, so a colour hardcoded
into the board fails. It reads the fill inside a card against that ground and
requires it to sit above it, so a card flattened back onto the strip fails. It
puts the pointer on a card's ID and requires the board
to survive it, then clicks and requires the full ID on the X11 clipboard. It
measures the epic on every card line that carries one against that card's
own content edge, reading the card's fill from between the name and the border
so the border cannot stand in for the name it is checking. It presses both
text-size buttons, requiring the first to repaint the board and the second to
undo it; that comparison crops out both the 34px titlebar and the 24px status
bar, because an independent badge focus repaint and the status bar's live
CPU/MEM sparkline can otherwise stand in for a font difference that never
happened. It finds the pinned board's
bottom bar from the last long run of known board ground in a live-height column,
drags it sixty pixels down, and requires both that the board paints that much
taller and that its region's published rows drop — then drags it back and
requires the rows to return exactly. Pin and resize run before any split changes
the topology. The split re-parks `WorkspaceInfo` for the source region too,
which re-asks the real (bd-less) server for its board and gets a genuine
`NotDetected` in reply — not simulated. The side-by-side phase waits for that
real reply on the share-tap wire, scoped to frames recorded at or after the
split, before installing the controlled snapshot: share-tap relays real and
injected messages through one ordered channel, so once the real reply is on
the wire record every later injection is guaranteed to reach the client behind
it, closing the race a fixed sleep could not. It then pins that
region, then focuses its neighbour and requires the reservation to remain local.
It pins a board in the second region too, requiring that neither board disturbs
the other and that the region divider still separates the two open boards. The
lower-region badge runs last and exact-compares its connected-node foreground
mask with the titlebar mark before proving its label selects without pinning and
its mark hovers and pins. It reads the badge of three priorities down one lane — P0, P1 and P2, three
different hues — and requires each to carry measurably less colour than the
rank above it. The three are compared as a ratio rather than a margin: the ranks are
about a fifth apart by design, so a fixed number of levels would either pass a
flat ramp or fail a fine one. During a drag it checks compact border feedback
for an accepted Done target and a rejected Backlog target, while the rejected
lane's lower ground stays unchanged. It then injects a board whose every queue
has run dry and requires the first card's slot not to be one flat colour. It
finally names a rooted workspace and requires the matching
`RequestBeadsBoard` on the wire tap, so the trigger the injected snapshot
bypasses stays covered.

## Beads Flow Layout Engine

The Flow strip's graph geometry is pure client logic: it accepts an already-admitted `BeadsEpicGraph`, returns typed layout data, and performs no I/O or tracker access.

Already-admitted is the load-bearing word. [[server#Server#Beads Flow source cache#Flow graph admission]] refuses a cycle, a disconnected member, an external blocker, and an over-bound epic before the wire, and [[protocol#Client Messages#Beads epic graph]] carries that decision as a typed outcome rather than an empty option. So the client has exactly two cases — a graph it can lay out, or Lanes — and this module carries no degenerate-shape handling. Its geometry is pinned against the normative mock by [[test#Test Harness#GPUI Client Headless Suites#Beads Flow visual contract]] and its pure logic by [[test#Test Harness#GPUI Client Headless Suites#Flow layout and paint-path guard]].

[[crates/scribe-client/src/beads_flow.rs#IndexedGraph#new]] validates the bounded graph and [[crates/scribe-client/src/beads_flow.rs#longest_path_ranks_indexed]] then assigns every issue its maximum blocker distance from a root. Unknown endpoints, duplicate ids, empty or over-bound graphs, and an in-memory cycle fail as [[crates/scribe-client/src/beads_flow.rs#FlowLayoutError]] instead of leaking malformed geometry or looping. `bd` itself refuses cycles, but this boundary remains defensive because the ranking algorithm requires acyclicity.

[[crates/scribe-client/src/beads_flow.rs#ExpandedGraph#add_edge]] inserts one virtual node in every intermediate rank crossed by a skip edge. [[crates/scribe-client/src/beads_flow.rs#ExpandedGraph#barycenter_pass]] then makes one downward pass, ordering each rank by the mean predecessor position with stable input order as the tie break. [[crates/scribe-client/src/beads_flow.rs#layout_flow]] places only real nodes after that ordering; dummies remain internal to rank ordering and never enter the exported layout.

[[crates/scribe-client/src/beads_flow.rs#FlowMetrics]] derives rank pitch from node width plus gutter and row pitch from node height plus gap. The normative 214×24 node, 28px gutter, 10px row gap, and fixed 139px graph band yield row budgets of 5 at scale 0.8, 4 at 1.0, and 2 at 1.6. A real rank wider than the current budget returns `RankTooWide`; the strip never grows a vertical scroll axis.

Wire routing follows the mock's orthogonal rails. Adjacent ranks use two half-gutter stubs around a vertical dogleg; skip edges use an 8px exit and entry around the nearest long-haul lane. [[crates/scribe-client/src/beads_flow.rs#union_wire_runs]] groups intervals by axis and offset, splits them at every endpoint, and applies `Traced` over `Base` over `Dimmed` on each atomic interval. Shared translucent rails therefore paint once, while a traced path can light only its half of a shared gutter.

[[crates/scribe-client/src/beads_flow.rs#render]] lowers an admitted graph and its layout into the compact 197px strip: the 34px Flow band, rank ruler, 214×24 nodes, orthogonal one-pixel wire segments, clipped-edge fades, and a horizontal position bar. The strip's own floor (with its resize grip) is painted once by the enclosing [[crates/scribe-client/src/beads_board.rs#render]], not duplicated inside the Flow renderer -- both lanes and Flow share that one floor, at the bottom of the same board rect, so a second one behind it would only ever repaint hidden pixels. It reads only named [[crates/scribe-client/src/beads_board.rs#BeadsBoardColors]] slots, so every Flow surface follows the live theme. The strip carries no origin of its own: it fills the slot inside [[crates/scribe-client/src/beads_board.rs#board_shell]], which has already positioned itself absolutely over its region, so `FlowRender` takes the viewport *width* it clamps the scroll and position bar against and never a rect. A renderer that positioned itself at the board's own `rect.x`/`rect.y` applied that offset a second time -- a no-op in the origin region, where both are zero, and in any other region it painted the whole strip outside the board's own clip, so that region kept showing A2 while its graph sat in the store. `FlowRender` takes the cursor, horizontal offset, trace classes, workspace-owned focus/action controls, and the band's own `FlowBandControl` as explicit seams: mode entry and exit, scrolling, panel retargeting, trace selection, and liveness remain outside the renderer. A missing node control is a typed [[crates/scribe-client/src/beads_flow.rs#FlowRenderError]], preventing a painted node from silently losing its AccessKit button role, Tab stop, Enter/Space activation, or blockers/dependents description. [[crates/scribe-client/src/beads_focus.rs#flow_node_control]] marks each stable control handle as a tab stop, and the terminal focus repair recognises a focused node so the next repaint cannot return it to the PTY. The epic chevron paints as inert text with no id, role, or handler -- by construction unreachable to a pointer, the keyboard, or AccessKit, since GPUI never builds an accessibility node for an element with no [[crates/scribe-client/src/beads_flow.rs#render|`.id()`]]. The band's own `← LANES`, the mode pair's `LANES`, and every graph node are real Buttons; the mode pair's `FLOW` member is a `Role::Tab` with `aria_selected(true)` and no handler of its own, a selected-state indicator rather than a control.

### Flow mode entry, exit, and scrolling

A board paints lanes or a Flow graph in the same strip, and the workspace owns which.

Opening a card is unconditional for the panel and conditional for the strip. The card click still runs [[crates/scribe-client/src/beads_panel.rs#BeadsPanels#open]] exactly as it always has, then asks [[crates/scribe-client/src/beads_board.rs#BeadsBoards#request_card_flow]] for the epic graph. A card with no `parent_epic_id`, a board with no `beads_flow` capability, and every server refusal all leave the board in lanes with no notice — the panel already opened, so there is nothing to recover from. That is the Q3 rule: no graph, no Flow.

[[crates/scribe-client/src/beads_board.rs#PendingFlow]] is the fence that makes a late reply safe. It holds the epic and the cursor as *latest intent* rather than per request, and its *presence* is the fence: mode exit, workspace loss, `NotDetected`, and a reconnect that withdrew the capability each drop the entry, so a reply that outlived its request finds nothing to match and cannot re-enter Flow. A reply naming a different epic is refused by the `epic_id` check. Two clicks on one epic therefore collapse to the second: [[crates/scribe-common/src/protocol/beads.rs#BeadsEpicGraph]] carries graph content and no cursor, so honouring whichever reply arrives first against the newest intent lands on the card the reader actually asked for, and its twin is spent against the same fence. Neither a generation counter nor a request id on the wire would add anything: two replies for one epic cannot differ while the graph is frozen, and an earlier monotonic generation was removed once it proved to be compared against nothing.

[[crates/scribe-client/src/beads_board.rs#BeadsBoards#apply_epic_graph]] lays the graph out once and stores it in [[crates/scribe-client/src/beads_board.rs#FlowView]]. Board polling continues underneath and never touches it — a strip that re-ranked itself under the pointer would move the node a click was travelling towards. Only a text-scale change re-lays it out, through `relayout_flows`, and a graph that no longer fits the row budget returns to lanes rather than clipping nodes out of sight. Successful opens also append their workspace to an open-order queue, moving an already-open workspace to the tail; cleanup follows exit, region loss, capability loss, and relayout drops.

Escape reaches [[crates/scribe-client/src/beads_board.rs#BeadsBoards#exit_latest_flow]] only after the detail panel has declined the key, so a focused panel always dismisses before the strip changes mode. It exits the queue's tail — the genuinely most recently opened Flow, not the numerically largest workspace UUID — and Escape never strands a reader in lanes with the panel they were reading still open. The band's own `← LANES` and the mode pair's `LANES` reach the identical `exit_flow` call through [[crates/scribe-client/src/beads_focus.rs#flow_band_control]]'s one `on_exit` callback, each behind its own stable `FocusHandle` -- [[crates/scribe-client/src/main.rs#TerminalView#flow_band_for]] hands out the cached pair while a strip is in Flow and a throwaway pair otherwise, since one `BeadsBoardRender` shape serves lanes and Flow alike but only Flow ever mounts it. [[crates/scribe-client/src/beads_flow.rs#flow_exit_control]] builds both controls, preserving their separate ids, labels, and focus handles. Pointer and Enter/Space both reach it: GPUI turns a focused, `on_click`-bearing element's Enter/Space key-up into a synthesized click by itself, so the control's own `on_key_down` only has to stop the keystroke from reaching the PTY, not call the callback a second time. The wheel is claimed by the Flow strip alone: in lanes the same gesture belongs to the lane bodies underneath. Either wheel axis drives the one axis Flow has, clamped to the graph, because a rank too wide for the row budget fails layout instead of growing a vertical scrollbar. Claiming and clamping are separate: the strip stops propagation for every wheel it handles and only refreshes when the offset actually moved, so wheeling at either end of a graph cannot fall through to the pane behind the board -- the same rule scribe-uu2y set for a swallowed press's release.

The clamped offset also decides the edge fades and the position bar: [[crates/scribe-client/src/beads_flow.rs#edge_fades]] paints the left fade only once `scroll_x` has moved off zero and the right fade only while `scroll_x` is still short of the same `max_scroll` the scrollbar clamps to, so a graph that fits the strip shows neither, one scrolled to the origin shows only the right fade, one scrolled to its end shows only the left, and everywhere between shows both. Both fades render as a `linear_gradient` from the board's own ground colour to that ground at zero alpha, never a literal mock colour, so they move with the theme like every other Flow surface.

Tab and Shift+Tab auto-scroll the landed node into view (A3-I6). [[crates/scribe-client/src/beads_board.rs#BeadsBoards#scroll_flow_node_into_view]] moves the offset only as far as the clip needs -- flush with the node's left edge if it entered clipped on the left, flush with its right edge if clipped on the right, untouched if it was already fully visible -- rather than centring or homing to either end. [[crates/scribe-client/src/main.rs#TerminalView#sync_board_focus]] is what calls it: the per-frame focus poll in [[crates/scribe-client/src/beads_focus.rs#BoardFocus#sync]] that feeds the hover trace also tracks, per workspace, which node held focus last frame, and reports only the rising edge into a *different* node for scrolling. Without that edge check every frame would re-home the view while a node already held focus, fighting any wheel scroll the reader took since. A pointer click reaching this same path is harmless, not special-cased away: a clicked node is by construction already on screen, so the clip check finds nothing to do.

Pin, height, lane pin, and text scale all live outside `FlowView`, so a round trip through Flow and back leaves the strip exactly as the reader left it. A2 has no scroll state or axis: whole-row clipping, ellipsis, and the overflow cue are its A2-R1 overflow contract. Below the fixed 197px Flow module height the same workspace paints A2; growing the stored board height back restores the still-frozen Flow. Board pins, lane pins, non-default heights, and text scale also round-trip through the window geometry record, while transient drawers and Flow state die with the window. Two regions side by side each enter, leave, pin, and resize on their own; text scale is intentionally window-wide.

Painting reads the graph as owned data, never through the store. [[crates/scribe-client/src/main.rs#TerminalView#render_beads_boards]] takes the board guard once per board while it assembles that strip's inputs, so [[crates/scribe-client/src/beads_board.rs#BeadsBoards#flow_snapshot]] copies the graph, layout, cursor, offset, trace, and live ids out under that guard and hands them to the strip on `BeadsBoardRender`. The guard is released before the cached strip renders, so a strip that looked itself up would not deadlock; it would read a value the cache diff never sees and keep replaying it stale. Event closures still hold the `Arc` and still lock, which is correct: they write, and each asks for its own frame.

### Retargeting the panel from a Flow node

Activating a node moves the cursor and the panel follows; the strip stays on the graph it opened with.

[[crates/scribe-client/src/beads_focus.rs#flow_node_control]] composes the two halves, and [[crates/scribe-client/src/beads_board.rs#BeadsBoards#move_flow_cursor]] is the gate rather than a first step: it already refuses a re-click on the cursor and any id outside the frozen graph, so hanging the panel request off its result is what keeps a re-click free of a request instead of sending one that happens to produce the same view. Only when it returns true does [[crates/scribe-client/src/beads_panel.rs#BeadsPanels#navigate_to_issue]] retarget the open panel.

No second graph is fetched and nothing is re-laid out. The epic, the ranks, and the wires are the ones the strip opened with, and the band's opened tag follows because it reads the cursor directly. The rank ruler is the deliberate exception: NOW names the rank the reader is on, so the ruler travels with the cursor while the graph beneath it stays fixed.

A closed panel is not reopened. Clicking a node then moves the cursor alone, because the reader dismissed the panel and a graph click is not a request to bring it back.

### Tracing a chain by hovering

Hovering a node lights the chain it belongs to and dims everything else, which is the question a dependency tracker exists to answer and no column layout can.

[[crates/scribe-client/src/beads_flow.rs#FlowTrace#from_hover]] resolves membership as the ancestor closure, the descendant closure, and the hovered node itself — not a direct-neighbour query, because "what did this wait on" and "what does it release" are both transitive. Hover is state and the renderer is pure, so the closure is computed once per change and handed back through `FlowRender::trace`; `None` is the at-rest Base treatment and needs no separate flag.

An edge lights only when *both* endpoints are lit. A node at the fringe of the closure still has edges leaving the traced path, and brightening those would claim a relationship the trace does not have. Classes go to [[crates/scribe-client/src/beads_flow.rs#union_wire_runs]] rather than to whole edges, which is what lets a traced path light only its half of a shared gutter while the rest of that rail stays dim.

The chip states closure counts, not direct ones: the normative mock reads `releases 3 · blocked by 1` over a node with a single direct dependent, and closure is also what makes the chip describe the five nodes lit beside it. It is placed from the hovered node's own box, so it travels with the graph under a scroll.

Hover and keyboard focus raise the identical trace: Tab can land a Flow node's focus on a different node than the one the pointer still rests on, so [[crates/scribe-client/src/beads_board.rs#BeadsBoards#set_flow_hover]] takes a `FlowHoverSource` (`Pointer` or `Focus`) alongside the issue id, the same per-source bitmask [[crates/scribe-client/src/beads_board.rs#BeadsBoards#hover_lane]] already uses for a collapsed lane's drawer. Entering a *different* node than the one currently tracked replaces it outright -- only one node is ever traced -- but entering or leaving a source on the node already tracked merges into its existing bitmask instead, so a pointer leaving while focus still holds the same node (or the reverse) cannot erase a trace the other source still wants open. [[crates/scribe-client/src/beads_focus.rs#BoardFocus#sync]] is the poll: GPUI has no per-element focus-in/out callback, only `Window::on_focus_in`/`on_focus_out` subscriptions a free-function board renderer cannot register, so every visible Flow node's `is_focused(window)` is read once per frame, in the same pass and for the same reason the collapsed-lane tabs' keyboard focus is polled instead of subscribed to.

`set_flow_hover` still returns whether anything changed, but only `hovered_issue_id` -- the field the renderer actually reads -- decides that answer; a source joining or leaving an already-traced node moves the bitmask without moving `hovered_issue_id`, so it schedules no repaint, the same way re-entering an already-traced node from one source repaints nothing. A leave is honoured only for the node that owns the current trace: pointers cross borders in an arbitrary order, so an unfiltered leave from the node just departed would erase the trace the newly entered node had already set. Because the whole trace is one value behind one refresh, entering and leaving each restore every node and wire in a single frame rather than easing elements back independently — there is no per-element animation to interrupt, so a reduced-motion setting changes nothing about the final frame.

Hover never survives its graph. It is cleared when a graph is opened, so a re-entered Flow starts untraced rather than resuming a trace whose pointer left long ago.

### Reading liveness from a node

A halo on a node means a machine is running on that issue *here, now* — not that someone claimed it.

The two facts come from different places and only one of them is evidence. `bd` records an assignee, which outlives the process that set it: a run that crashed last week still owns its issues. Scribe additionally knows which of its own sessions is alive, so [[crates/scribe-client/src/beads_board.rs#BeadsBoards#set_focused_issue]] keys liveness on [[crates/scribe-common/src/protocol.rs#ServerMessage]]'s `IssueFocused` binding and nothing else. `assignee` supplies only the agent's name once the binding has already established that something is running. That is why an agent Scribe cannot see paints no halo rather than a guess: a missing halo is a gap in what Scribe can observe, while a false one would be a claim about a process that is not there.

Bindings are keyed by session, not by issue, because their lifetime is the session's. Two agents on one issue each hold their own entry, so the first to exit leaves the halo standing for the second. `None` clears, and it is the same frame the server sends when the agent moves on, its session ends, or its client disconnects — one message shape for every way liveness can end, which is what stops a halo outliving its work. The server delivers these to the window's registered local owner alone ([[crates/scribe-server/src/ipc_server.rs#set_focused_issue]]), so a binding cannot cross windows and the client needs no ownership check of its own.

A binding does not survive the connection it arrived on. The server drops its own bindings when the owner connection goes away and does not replay them on attach, and it skips the clear for a session it already holds unbound, so a binding kept across a reconnect could never be removed. [[crates/scribe-client/src/beads_board.rs#BeadsBoards#reconnected]] therefore forgets every binding when a new `Welcome` arrives; a still-running agent's halo returns the next time it reports its issue.

The renderer receives the live set as `FlowRender::live_issue_ids` and stays pure. [[crates/scribe-client/src/beads_flow.rs#node_dot]] gives a live node the progress hue filled with a ring of [[crates/scribe-client/src/beads_board.rs#BeadsBoardColors]]'s `agent_halo` — that same mark at a fifth of its alpha, so ring and dot cannot drift apart across themes — and liveness outranks the queue treatment, including Done's recessive one, because a machine running on a closed issue is still the line worth reading. [[crates/scribe-client/src/beads_flow.rs#agent_name]] shortens `bd`'s generated `codex-implement-ready-run-<stamp>.<id>` to its leading segment; the full string cannot fit a 214px node beside a title, and the leading segment is the part that answers who is on this. A live node with no recorded assignee keeps its halo and simply shows no name, since the absent field is the label rather than the evidence.

[[crates/scribe-client/src/beads_flow.rs#node_accessible_name]] appends the same fact to the node's spoken name. A halo is unavailable to a reader who cannot see it, and liveness is the one thing on the node that the state label does not already carry.

## GPUI Titlebar

The terminal retains OS-owned outer window decorations and renders its integrated
tab bar below them. The pure layout/decay math lives in a testable module; the
interactive tab chrome is a `gpui::Entity`.

Remote desktops use the theme accent to tint the tab strip, pane gaps and status bar as one frame. [[crates/scribe-client/src/titlebar.rs#TitlebarView#remote_stitch]] fills the existing 5px gap above the tabs with diagonal marks, so the cue survives a full row and does not depend on color. It takes no tab space and leaves terminal colors intact. [[crates/scribe-client/src/main.rs#native_titlebar]] and [[crates/scribe-client/src/titlebar.rs#TitlebarView#set_remote_host]] name the destination in the OS title and accessible title bar label. Local windows keep the plain Scribe title and untinted ground.

Linux backend selection preserves
native decoration ownership on GNOME rather than drawing a replacement frame;
see [[rendering#Chrome Rendering]].

 holds the display-independent logic ported from the winit  — the self-decaying attention-flash envelope (, additively blended by  without touching alpha), fixed-width title truncation (), the colored context-% suffix banding with pulse suppression (), the workspace-badge gate (), and the drag-reorder slot math (, walking tab edges rather than an `f32`→`usize` cast). Known context is always visible: Ok uses fixed `#5fa05f`, while Warn and Danger keep their existing colors. Colors stay sRGB in  because GPUI performs its own sRGB→linear conversion at paint time.

Tabs wear a browser-style raised card: an active, hovered, or flashing tab's fill is an absolute child inset `TAB_CARD_TOP_GAP` (5px) from the strip's top edge ([[crates/scribe-client/src/titlebar.rs#tab_card]]), rounded at its top corners and running to the band's bottom edge, while resting tabs paint no fill and sit flat on the strip. No hairline closes the strip off — the ground-tone band meets the work area directly — and because the active card wears `tab_bar_active_bg` (the pane fill), the active tab reads as opening into the content below it, the way a browser tab meets its toolbar. The strip and pane gaps share `tab_bar_bg` from [[crates/scribe-client/src/main.rs#TerminalView#theme_palettes]], so the titlebar band and the pane gaps are one surface and the active card — wearing the pane fill — reads as a pane against both, the layered chrome mock's two-surface model (`--ground` under `--pane`). Active splits into two tiers ([[crates/scribe-client/src/tab_bar.rs#TabShown]]): every region's shown tab keeps the raised card — its open-tab marker — but only the window-focused region's shown tab (`Focused`, promoted in [[crates/scribe-client/src/main.rs#TerminalView#partition_tab_strip]] from the shell's focused workspace) wears the keyboard mark: [[crates/scribe-client/src/titlebar.rs#focus_mark]], a short accent bar leading the title in the workspace's effective accent — quiet gray until a project names the workspace — plus the bright title and standing close button. Other regions' shown tabs go quiet (dim title, hover-only close), so the mark answers "where is my keyboard" while the card answers "which tab is open here".

### Painted tab geometry

Where a tab sits is read from where it was painted, never computed: [[crates/scribe-client/src/painted_tabs.rs#PaintedTabs]] holds every tab's painted box in one window, keyed by session, plus every open landing gap's.

Tabs flex beside a workspace pill whose width follows its text, so their position is a layout result. Every earlier attempt to reproduce it (equal-share slots after a pill width estimated from its character count) drifted from what the user saw: the bridge under a lower bar's open tab, and the pinned board outline it opens, landed beside the card, and drops, landing gaps, and lower-bar swaps used the same wrong slots. Each tab and gap now records its own box from a zero-ink prepaint probe, the titlebar and the lower region bars into the same store (the titlebar owns it and [[crates/scribe-client/src/titlebar.rs#TitlebarView#painted_tabs]] shares it with the view), because one window's drag can move a tab between them.

Readers take it at the moment that matches what they draw or decide. The grid's bridges and board outlines read it while they paint, after the whole window's prepaint has recorded that frame. Drag geometry reads it at event time, which is the same last-painted frame GPUI's own hit testing uses: the cross-bar insertion index ([[crates/scribe-client/src/painted_tabs.rs#PaintedTabs#insertion_index]], measured against where the tabs rest so the gap it opens cannot move it), the ghost's landing ([[crates/scribe-client/src/painted_tabs.rs#PaintedTabs#landing_left]]), ghost and gap widths, and a lower bar's reorder. A sibling window answers a cross-window drop from its own store, which is why this is a store rather than per-element drop targets, which GPUI resolves only inside the window under the pointer.

Each frame starts in [[crates/scribe-client/src/main.rs#TerminalView#begin_painted_tabs_frame]]: tabs no bar holds any longer are forgotten and gaps are cleared for the frame's probes to record again. A tab whose slot is closing paints no probe and keeps its last full-width box, which is the width its ghost keeps.

### The open tab joins its pane

An open tab's card is the top of its pane card, not a box on the strip: it wears the pane's outline on its top and sides, and the grid bridges it across the gap into the pane.

Before this the active card was a borderless rectangle of pane fill with a 2px tick on top, ending at the band's bottom edge 6px above a pane card that kept its own top border and corners, so on a near-black theme it floated as a soft box with a bar over it. Three pieces make the join. [[crates/scribe-client/src/titlebar.rs#open_tab_edge]] gives an open tab's card the pane card's own outline (`TabBarColors::pane_edge`, the divider at 40% alpha, or the region accent where the pane wears its focus ring) on its top and sides through `tab_card`'s `edge`; hover and flash cards pass none and still float. Every bar insets its pill-and-tab run by [[crates/scribe-client/src/titlebar.rs#TAB_RUN_INSET]], which is the shell's `PANE_CARD_MARGIN`, so a tab card always sits over the pane card's straight top edge and never overhangs its side or rounds into its corner. [[crates/scribe-client/src/main.rs#TerminalView#render_tab_bridges]] then paints one bridge per open tab ([[crates/scribe-client/src/main.rs#paint_tab_bridge]]) in the grid band, after the panes and region bars: a strip of pane fill from the bar's bottom edge down over the pane card's top border, carrying the card's side outline, so the tab card, the bridge, and the pane are one outlined surface. Every open tab, titlebar and lower bar alike, is located by its session's painted box in the window's [[client#GPUI Titlebar#Painted tab geometry]] store, read when the bridges paint ([[crates/scribe-client/src/main.rs#TerminalView#open_tabs]] lists them; [[crates/scribe-client/src/titlebar.rs#TitlebarView#open_tabs]] supplies the titlebar's). The region's top card row is its pinned board's card when one is pinned (see the board reservation above), and its pane cards otherwise. A bridge is withheld when that row does not start exactly one card margin below the bar — a CI band is reserved there and the tab opens onto that instead — and it is clipped to the card's straight edge between its corner radii. The lower region bar's active tab now wears the same card and mark rather than a full-bleed fill, so the two bars read as one component.

The card and its bridge are painted by two entities: the titlebar paints the card on its own notify, while the bridge is a child of this view's grid. A tab switch therefore notifies the view at the end of [[crates/scribe-client/src/main.rs#TerminalView#switch_tab]] (and a pane-focus activation does the same), because without it the titlebar repainted the new tab's card while the grid kept the bridge under the old tab until the next unrelated repaint, which showed for a frame or two as a card whose edge broke at the strip's bottom.

A switch is not the only way a card moves: a tab opening or closing ahead of it, a pill resizing, or a drag's animated landing gap all shift it with no switch. Titlebar tabs flex, so their boxes exist only after the titlebar's prepaint measures them, which is after this view renders, and a bridge built at render time stood on the previous frame's box, offset from its card until some unrelated repaint. The bridges are therefore one `canvas` whose paint callback reads the painted-tab store and paints the strips as quads. GPUI runs prepaint for the whole window before any paint, so every bridge lands on the card painted in the same frame, with no follow-up frame and no extra notify. The canvas's own bounds give the grid origin for the same reason, instead of the grid probe's previous-frame record.

The second source of that same break was the Tab-key focus ring. A click focuses the tab's tracked handle for the frame before the terminal takes focus back, and the ring was a 2px element border, which is a box inset: the card and its outline moved 2px inside the slot the bridge is painted for and stopped 2px above the band's bottom, so the edge broke on every pointer switch. [[crates/scribe-client/src/titlebar.rs#keyboard_focus_ring]] is now an absolute child that insets nothing, and it is shown only while `Window::last_input_was_keyboard`, the same gate GPUI's own `focus_visible` uses, so a pointer-originated focus never paints it.

[[crates/scribe-client/src/titlebar.rs#TitlebarView]] assembles the custom chrome: move region, workspace group bars, integrated terminal tabs, and equalize control. Native decorations own window controls, and Settings opens from the status bar; equalize appears only when the focused tab has multiple panes. Activating it runs [[crates/scribe-client/src/main.rs#TerminalView#equalize_layout]], resetting every workspace-region and pane split to equal space — the same handler behind the status bar's balance button and the `equalize` keybinding (`ctrl+shift+e` by default), so the layout can be rebalanced without a pointer.

In a multi-workspace window the titlebar hosts tabs only for regions on the window's top row. [[crates/scribe-client/src/main.rs#TerminalView#partition_tab_strip]] splits the decorated strip: tabs of a region stacked below go to that region's own in-region bar (below), everything else stays in the titlebar, and each titlebar position keeps the [[crates/scribe-client/src/tab_session.rs#TabAddress]] of the tab it rendered so Select/Close/Reorder events resolve back to a region and a position inside it ([[crates/scribe-client/src/main.rs#TerminalView#titlebar_slot]]). `TabData::group_region_x` marks only the first tab of a physical region. Each region independently hosts [[client#Client#GPUI Client Spike#Project groups in one region]], including several headers on one row. [[crates/scribe-client/src/titlebar.rs#project_frame]] draws continuous edges across the label and its tabs. [[crates/scribe-client/src/main.rs#TerminalView#region_accent]] uses the selected group's color for the focus ring, drag preview and CI strip. A detected Beads board replaces the selected group's identity dot with its own clickable icon. Empty top regions retain a standalone focus and drag target.

An in-region bar carries the same drag-reorder its titlebar counterpart does, held in [[crates/scribe-client/src/main.rs#RegionChrome]] beside the bars it indexes into rather than inside `TitlebarView`, because the view renders those bars itself. Leaving it out made every tab below the first region the only unreorderable tab in the window. The target slot comes from the titlebar's own centre test, the dragged tab's centre against the bar's painted run through the shared [[crates/scribe-client/src/tab_bar.rs#reorder_target_index]], so both bars put the swap boundary at the same half-tab overlap. It used to come from pointer travel divided by `TAB_WIDTH`, because the run starts after a pill whose painted width no listener could predict; the painted-tab store now records where the run actually is. A bar's slots and its region's tab positions are the same index now that a region owns its tab list, so the swap applies directly through [[crates/scribe-client/src/tab_session.rs#TabSessions#reorder]] and a drag cannot leave its region by construction rather than by an offset staying in range. Every swap reports the tree for the same reason the titlebar does — that report is the only place tab order is durable.

A region below the top row carries the legacy client's per-workspace tab bar instead: [[crates/scribe-client/src/pane_shell.rs#PaneShell#region_bar_rects]] reserves the same live resolved tab-row height at the region's top (every pane-geometry consumer receives that value and shrinks through the same content-rect rule, so panes, dividers and hit-tests agree), and [[crates/scribe-client/src/main.rs#TerminalView#render_region_tab_bars]] paints the partition's [[crates/scribe-client/src/main.rs#RegionBarData]] with the same project headers, frames, raised selection, flash, AI dot, context suffix, tab stops and keys as the titlebar (see below). A lower tab draws a separator only against a neighbour in its own group. The lower pill label registers the same dedicated workspace drag marker as the titlebar labels and keeps its Beads child outside that grab surface. Empty lower regions keep their pill and focus their retained pane on click. Both strips are lowered through one paint skeleton in `titlebar.rs`, so a change to a tab's cell, content or pill is made once: [[crates/scribe-client/src/titlebar.rs#tab_cell]] is the cell (role and accessible name, the flex and width chain, the surface from [[crates/scribe-client/src/titlebar.rs#tab_card_fill]] and the recess of a tab in hand), [[crates/scribe-client/src/titlebar.rs#TabContent]] owns the content and its order, [[crates/scribe-client/src/titlebar.rs#project_pill]] with its label and Beads button builders is the pill, and [[crates/scribe-client/src/titlebar.rs#strip_slots]] with [[crates/scribe-client/src/titlebar.rs#DropGaps]] is the order of gaps, pills and tabs in a run. Each host adds only what it alone has. Both add focus tracking, the position in the set and [[crates/scribe-client/src/titlebar.rs#keyboard_focus_ring]], build their close and magnifier from [[crates/scribe-client/src/titlebar.rs#tab_control]], and resolve a focused tab's keys through [[crates/scribe-client/src/titlebar.rs#tab_key]]. The titlebar alone has the boundary mark, hover as view state and index-keyed events; the lower bar has its hover group and hover style, the pointer cursor, the border separator and handlers keyed by session. Child order is paint and hit-test order, which no compiler checks, so a change here needs the visual E2E scripts. Both tab renderers use the same compact `text_xs`, full-height, vertically centered row. `tests/e2e/visual/titlebar.sh` measures the real glyph box in both default 36 px bars, while `tests/e2e/visual/window-chrome-bands.sh` measures 16, 60, and 80 px rows through live reload. A bar tab is "active" when its session is the one the region shows ([[crates/scribe-client/src/pane_shell.rs#PaneShell#region_shown_session]]), independent of window focus, but only the focused region's shown tab takes the `Focused` tier's bright title and standing close button, in both bars; clicking selects by session id, and the bar-set shape is logged on change as the scripted oracle (`tests/e2e/visual/workspace-split.sh`).

A lower bar is a `TabList` of `Tab`s with the titlebar's names, selection and position, and each tab, its magnifier, its close button and the bar's Beads button is a tab stop. The project pill is a named button without one, as in the titlebar. [[crates/scribe-client/src/main.rs#RegionChrome]] keeps the focus handles by session, and by region for the Beads button, and [[crates/scribe-client/src/main.rs#RegionChrome#set_bars]] drops them with their tab. [[crates/scribe-client/src/main.rs#TerminalView#region_tab_key]] runs the arrows, Ctrl+Shift+arrows, Enter and Space through the handlers the pointer uses. It claims nothing else: Tab, shortcuts and typing reach the root handler, so unlike a focused titlebar tab a lower one does not swallow them. Choosing a tab gives the terminal the keyboard back when the key is released, as the titlebar does. Closing from the keyboard moves to the tab beside it, and when a focused tab ends or leaves the lower bars [[crates/scribe-client/src/main.rs#TerminalView#sync_strips]] focuses the terminal in that same frame. Pointer presses never focus a lower control. The handlers focus the terminal directly, because `defer_terminal_focus` reaches the window through the app and finds nothing while that window is dispatching an event.

After reconnect adoption, [[crates/scribe-client/src/tab_session.rs#TabSessions#order_by]] restores the strip's region order. Titlebar tabs expose stable AccessKit roles, selection, Click actions, close controls, AI state, context usage, and attention flashes. [[crates/scribe-client/src/titlebar.rs#TitlebarView#update_drag]] reorders as the dragged tab crosses a neighbour, while [[crates/scribe-client/src/titlebar.rs#TitlebarView#end_drag]] preserves click-to-select when GPUI arms a drag but no reorder occurs. [[crates/scribe-client/src/titlebar.rs#pane_title_pill]] builds a split-pane title pill, but nothing calls it yet, so split panes paint no title pill; `tests/e2e/visual/titlebar.sh` exercises the assembled bar.

### Window move region

Dragging empty titlebar space moves the window through an imperative
`Window::start_window_move()` call, not through a declared hit-test region.
`WindowControlArea::Drag` is kept for Windows but is a no-op on Linux.

Both the X11 and Wayland backends of the pinned GPUI revision implement
`on_hit_test_window_control` as an empty body, so the painted `Drag` hitboxes
are never consulted and the platform never starts a move on its own.
`start_window_move()` *is* implemented on both (`_NET_WM_MOVERESIZE` on X11,
`xdg_toplevel::_move` on Wayland), so [[crates/scribe-client/src/titlebar.rs#TitlebarView]]
drives it directly: a left press on the root titlebar records the press origin
in `move_arm`, and `advance_move_arm` starts the move once the pointer has
travelled `WINDOW_MOVE_THRESHOLD` px from that origin with the button still
held. A press that wobbles by a pixel stays an ordinary click. Mouse-up
disarms, as does a press outside the titlebar or any motion with no button
held — so a mouse-up lost outside the window cannot strand an arm that a later
press-and-drag would redeem.

The arm step is gated on `drag.is_none()`, so `None` means unarmed. GPUI
dispatches its bubble phase front-to-back, so a tab's own `on_mouse_down`
has already recorded the drag-reorder state by the time the root handler
runs — pressing a tab therefore reorders tabs and never moves the window. The gear, equalize,
and min/maximize/close buttons each stop propagation on left press for the same
reason, so a click with a pixel of pointer jitter cannot arm a move and swallow
the click. The same pattern is used by the settings window titlebar.

### Keyboard operation

Every interactive titlebar control is a GPUI tab stop in painted order: tabs,
their mirror and close targets, equalize when visible, settings, then
minimize, maximize, and close.

Their tracked focus handles are explicit tab stops with one shared tab index,
so GPUI insertion order supplies that sequence while equalize appears or
disappears.

Every tab's close node stays mounted in that order at zero opacity until its
tab is active or hovered, its tab has focus, or the close node itself has
focus. This keeps forward and reverse traversal stable because pinned GPUI
registers only mounted focus handles; focus reveals the glyph on the next frame.
The magnifier beside it ([[client#Client#GPUI Titlebar#Tab mirrors]]) follows
the same rule, but only hover or its own focus reveals it.

Tab traversal is scoped to the chrome: once a chrome control has focus, Tab
advances that order and Shift+Tab reverses it, and focused controls paint the
accent focus treatment so keyboard position remains visible without a pointer.
A focused terminal consumes plain Tab and Shift+Tab as PTY input (`\t` /
`ESC [ Z`) — tab completion is core terminal behavior — with
[[crates/scribe-client/src/main.rs#TerminalView#traversal_claims_tab]] as the
gate. Titlebar controls keep their own key handlers, so traversal continues to
work from any focused chrome stop.

Enter or Space activates the focused control once, and the press never goes on
to the terminal. On a tab, Left/Right move focus
between tabs, while Ctrl+Shift+Left/Right reorders the focused tab and retains
focus on it; neither route reaches the PTY. Closing a focused tab preserves
the active-tab invariant; the nearest remaining tab receives focus, while GPUI
continues its deterministic tab-stop order. Settings opens its singleton window,
equalize emits its normal titlebar event, and window controls invoke their
native operations.

Pointer activation is deliberately different from keyboard activation. A click
may focus the tab control for the duration of the event, but once the shell has
switched the live session it defers focus back to the terminal root so typing
resumes immediately without a second click.

### Strip shares the window ground

Verifies `TabBarColors` passes the theme's `tab_bar_bg` token through unchanged and that the token equals `ground_tone(theme.background)`, while the active card keeps the raw `tab_bar_active_bg` pane fill.

That identity is the mock's two-surface model: the strip and the pane gaps are one ground, and the active tab is a pane surface — there is no third strip-only color.

### Tab flash envelope self-decays

Verifies  peaks at 1.0, eases down mid-envelope, and returns `None` at or past `TAB_FLASH_SECS` (and for negative/NaN inputs) so the flash self-clears and cannot pin the redraw loop.

### Flash blends accent without touching alpha

Verifies  returns the base color unchanged for `None`, mixes toward the accent by `FLASH_MAX_MIX` at peak intensity, and preserves the base alpha channel.

### Titles truncate with an ellipsis

Verifies  leaves short titles intact, truncates an overflowing title to exactly the available columns ending in an ellipsis, and flags truncation (driving the tooltip hover target).

### Tabs divide the strip and titles use it

Tabs flex: each takes an equal share of its group bar up to
[[crates/scribe-client/src/titlebar.rs#TAB_MAX_WIDTH]] (230px, the layered
chrome mock's `max-width`), so a crowded strip divides the band while a lone tab
stays a tab rather than a bar-wide slab.

The cap needs no slot math of its own: every geometry consumer reads the
painted boxes ([[client#GPUI Titlebar#Painted tab geometry]]), so insertion
targets, the landing gap, drag ghosts, and the bridges all name the slot a
capped tab paints in, and a pointer in the bare run past the last tab resolves
to an append.

The bar itself is what makes that possible. A group row sizes to its content, so
its tabs had nothing to grow into and every one stayed at its `TAB_WIDTH` basis
no matter how wide the window was; the flowed (non-aligned) row now takes the
strip. An aligned multi-region bar already carried an explicit region width and
needed no change.

Titles carry no column budget. The label is a flex child wearing `truncate`, so
it already ends in an ellipsis exactly where its tab runs out of room; the
former fixed 22-column reservation cut every title short of the space it had —
a tab in a wide window showed twelve characters and an ellipsis with half its
own width empty. Both bars render `tab.title` directly and let the layout end
it, so the two cannot drift apart again. `TAB_WIDTH` survives as the flex basis
and as the fallback for a tab no frame has painted yet, never as an appearance
setting.

Drag-reorder follows the painted geometry rather than the basis: every tab
carries a zero-ink probe ([[crates/scribe-client/src/painted_tabs.rs#PaintedTabs#tab_probe]])
that records its painted left edge and width, and
[[crates/scribe-client/src/titlebar.rs#TitlebarView#tab_geometry]] feeds that
to [[crates/scribe-client/src/tab_bar.rs#reorder_target_index]] and sizes the
drag ghost. A tab that grew to fill the strip would otherwise be dragged against
a 176px grid it no longer occupies, and side-by-side regions give each group its
own width, which one first-tab measurement could not express.

The tab in hand is a cursor-following ghost, not a slide inside its bar. Both
drag markers (`TabDrag` and the view's `RegionTabDrag`) carry a
[[crates/scribe-client/src/titlebar.rs#TabDragGhost]] sized to the tab's
painted width and the bar's height, and GPUI's native drag overlay paints it at
the press offset inside the tab's hitbox, so the ghost starts exactly where the
tab was under the pointer and follows it anywhere in the window, over the bar
it will be dropped on included. The ghost is a lifted card: opaque (a
translucent one let the strip and the tab beneath bleed through its title),
rounded on every corner, filled a step above the open-tab fill
([[crates/scribe-client/src/tab_bar.rs#lifted_tone]], the fill pulled 14%
toward the text colour) and outlined in the accent, capped with a 2px accent
bar, with a two-layer drop shadow, and it rises a few pixels out of the strip
as it is picked up. The fill step exists because the open-tab fill is the
terminal background, which on a theme with a pure black background (`wez`) is
black on a near-black strip: the card in hand read as an empty slot, and its
shadow vanished on black. The
`on_drag` constructor records GPUI's grab offset in the ghost so a later
settle can start from exactly where the card was painted. While the pointer
is still in the source bar the slot it left is
[[crates/scribe-client/src/titlebar.rs#drag_placeholder]], an empty recess in
the strip's own tone that keeps the eye on the card in hand. The earlier in-bar
slide was clamped to the source bar, so a tab dragged toward another region
visibly stayed home while the move committed on release, and users read that
as the drag doing nothing.

A bar a drag is aimed at opens a gap where the tab will land
([[crates/scribe-client/src/titlebar.rs#drop_gap]]): a landing card, an accent
hairline over a faint accent tint, one slot wide, pushing the later tabs
aside. At the same time the dragged tab's own slot closes
([[crates/scribe-client/src/titlebar.rs#narrowed_slot]]), and it reopens if the
pointer comes back. The gap's slot is the boundary
[[crates/scribe-client/src/painted_tabs.rs#PaintedTabs#insertion_index]] resolves
between the bar's painted tab centres, and a released tab's ghost settles onto
the gap's own painted box
([[crates/scribe-client/src/main.rs#TerminalView#tab_drop_slot_rect]]). This
replaced a 3px insertion mark plus an accent outline and wash over the whole
receiving workspace, which read as noise and still left the landing slot to be
inferred.

Every one of those widths moves through
[[crates/scribe-client/src/tab_drop_motion.rs#TabDropMotion]], a pure tween set
retargeted from wherever each width is now. GPUI's `with_animation` restarts
from its start value when its key changes, so the first version could open a
gap but not move one: the gap jumped between slots, and a lower bar's closed
slot snapped back open. Gaps are keyed by the tab beside them
([[crates/scribe-client/src/tab_drop_motion.rs#GapSlot]]: before a tab, after a
bar's last tab, or in an empty bar), never by index, so the keys are unique
across a window's bars and a tab arriving cannot shift a gap onto its
neighbour. Moving between slots closes the old gap while the new one opens,
their widths summing to one slot, so the tabs between them slide; crossing
bars closes one bar's gap as the next opens. With motion off (`reduce_motion`,
which the visual E2E image sets) every width lands at once.

The shell resolves one [[crates/scribe-client/src/tab_drop_motion.rs#TabDropTarget]]
per frame in [[crates/scribe-client/src/main.rs#TerminalView#sync_tab_drop_motion]]:
the gap, and the closed slot (the dragged tab while it is aimed elsewhere, or
a released tab still on its way). It animates the lower region bars it paints
from its own motion and hands the titlebar the same target in a
[[crates/scribe-client/src/titlebar.rs#TitlebarDropPreview]]; the titlebar
animates its groups from its own copy. Each requests animation frames only
while a width is moving.

Release is held until the server's list moves the tab
([[crates/scribe-client/src/main.rs#TerminalView#begin_tab_drop_settle]]):
the ghost settles from where GPUI last painted it into the gap, the gap stays
open, and the tab's old slot stays closed. Without the hold the round trip
showed the tab back in its old slot and the gap snapped shut, then both jumped
again when the list arrived. The hold ends as soon as the tab arrives, or after
`TAB_DROP_SETTLE_HOLD` if the move was refused. On the frame the tab arrives its
gap is snapped shut rather than closed, because the tab now fills it and a gap
still closing beside it would leave two slots of room for one tab; the
`landings` count in the titlebar's preview carries that one-frame event. A cross-window drop hands the
destination's preview to its own settle
([[crates/scribe-client/src/main.rs#TerminalView#settle_guest_tab_drop]]).

A titlebar drag that leaves its own group bar is never treated as a jittered click on release (`DragState::left_bar`). That path exists so an engaged-but-unmoved press still selects its tab, but a drag aimed at another section never reorders either, and selecting it switched the source section onto the dragged tab just before the move took it away: the source then showed a neighbour instead of the tab it had been showing, and the selection's own attach and tree report raced the move.

After [[crates/scribe-client/src/main.rs#TerminalView#tab_bar_target]] checks both bars, [[crates/scribe-client/src/main.rs#TerminalView#region_body_tab_subtree_target]] accepts drops over another region's panes, boards or bands. The tab appends to its project, or to the end of the strip for a new project. At a shared boundary the gap appears before the next label when finishing the previous group and after that label when starting the next group.

### Tabs between and out of windows

A tab drag can leave its window: into a sibling window's bar or region, out into a new window of its own, or, for a window's only tab, carrying the whole window with it.

[[crates/scribe-client/src/main.rs#TerminalView#update_tab_subtree_drag]] decides the outcome on every pointer move, and the order is the priority. A sibling window under the pointer wins: [[crates/scribe-client/src/main.rs#TerminalView#resolve_external_tab_drop]] asks each sibling, through [[crates/scribe-client/src/main.rs#TerminalView#adopt_guest_tab_drop]], whether the root-relative pointer is over one of its bars or regions, with the same `tab_subtree_target_at` geometry a local drop uses and no region excluded. That sibling then opens its landing gap and paints the ghost card itself, because GPUI cannot paint a drag view outside the window that owns it. This is X11 only, gated like workspace drags by `cross_window_pointer_supported`; Wayland and macOS use the palette rows for this destination. Next, [[crates/scribe-client/src/workspace_drag.rs#tab_tear_armed]] arms tear-out once the pointer leaves the window or sits in its left, right, or bottom 8px band; the top band is excluded because the tab strip lives there, and no bar under the pointer ever arms. While armed inside the window, [[crates/scribe-client/src/titlebar.rs#new_window_chip]] rides beside the pointer next to GPUI's ghost. Once the pointer leaves the window GPUI paints nothing, so the user saw nothing in hand and no sign of what a release would do; [[crates/scribe-client/src/main.rs#TabTearPreview]] takes over there: a small `WindowKind::PopUp` window (override-redirect on X11, placed by the client through [[crates/scribe-client/src/monitor.rs#place_popup]], never focused or managed) that follows the pointer and shows a miniature of the window a release opens, the tab card in its strip over a pane band reading "New window". The tab card is placed under the grab point exactly as the in-window ghost was, so the hand-over at the edge is seamless. It is made click-through with an empty input shape ([[crates/scribe-client/src/monitor.rs#make_click_through]]) so the X server's hit test still names the real window under the pointer, which is what sibling drops depend on. It closes when the pointer comes back in, lands over a sibling (which paints its own ghost), or the drag ends. Wayland has no root pointer to place it with, so it keeps the chip alone. Only when neither applies does the in-window target from earlier sections resolve.

Release ends every bar's own drag state first ([[crates/scribe-client/src/main.rs#TerminalView#finish_tab_subtree_drag]] calls the titlebar's `end_drag` and clears the region bar's). The bars normally do that from their own mouse-up listeners, but a release outside the window reaches a bar only through GPUI's capture-phase `on_mouse_up_out`, where the root's handler runs first and stops propagation; left set, the titlebar went on painting whichever tab next occupied the dragged slot as the tab in hand, a blank recess with no title, after every tear-out. Release then commits one of three server transactions, none of which moves anything locally. A sibling target sends a cross-window `MoveWorkspace` with `MoveTab` ([[crates/scribe-client/src/main.rs#TerminalView#commit_external_tab_drop]]). An armed tear-out sends `TransferTab` through [[crates/scribe-client/src/main.rs#TerminalView#begin_tab_transfer]], which reuses the workspace tear-out coordinator, so retries, idempotency, and the claimed-window open at the release point with the source size are shared; `WorkspaceTransferRequest::tab` selects the frame, and a retry waits for a connection that negotiated `tab_transfer`, since an older server cannot decode `TransferTab`. An in-window target keeps its same-window `MoveTab`.

A window's only tab never tears out into a second window; dragging it out carries the window itself, as a browser does, and needs no server transaction. Where no sibling can be a target (Wayland, macOS, an older server, or a lone window), arming calls [[crates/scribe-client/src/main.rs#TerminalView#hand_sole_tab_to_window_move]], which ends the drag and hands the window to the compositor's live `start_window_move`. On X11 with other windows open that handoff would be wrong: the live move owns the pointer for the rest of the gesture, and a sweep toward a sibling crosses this window's edge band and the gap between windows first, so the window would be carried along instead of its tab being dropped. There the drag stays a drag, a sibling under the pointer still wins, and a release over empty desktop places the window at the release point with the grab point under the cursor ([[crates/scribe-client/src/main.rs#TerminalView#carry_window_to_release]]). Dropping a window's last tab into a sibling closes the empty source.

Every drop shows and focuses the tab where it lands. The server activates the moved tab in its destination leaf, and [[crates/scribe-client/src/main.rs#TerminalView#apply_pending_drop_focus]] focuses its region (and, for a cross-window drop, raises the window) once the authoritative list puts the tab there. It deliberately waits for that list, since activating the tab while it still sat in its source would switch the source onto it just before the move took it away. Escape and window blur cancel a held drag and clear any sibling preview; blur previously cancelled only workspace drags. The palette's `MoveTabToNewWindow` and `MoveTabToWindow` rows reach the same two transactions without a pointer, on every platform.

Reordering only happens while the pointer is inside the dragged tab's own bar.
`TitlebarView::update_drag` takes the full pointer and freezes the slot when
it leaves the band or the group's painted run; the region bar's `on_drag_move`
gates `update_region_drag` on `point_in_workspace_tab_bar` the same way. Before
this the source strip kept shuffling from the pointer's x while the ghost sat
over another section, which contradicted what the pointer showed.

A titlebar drag reorders inside the dragged tab's own workspace group
([[crates/scribe-client/src/titlebar.rs#TitlebarView#group_of]]) and nowhere
else: the target index is clamped to the group's run. The strip used to walk the whole row, so a tab dragged toward a
side-by-side region was moved across the group boundary inside `TitlebarView`
while the shell dropped the cross-region `ReorderTab` and re-set the strip on
the next frame. The view's drag then pointed at a different tab than the one
the user held, the subtree drag reset to that tab's identity, and the release
resolved no move at all, which left the top row of a wide window the only bars a
tab could not cross. The cross-region transfer belongs to the shell's release
path, so the titlebar now declines it by construction.

### Tab mirrors

A magnifier beside a hovered tab's close button opens that tab's focused pane in a floating window centred over the source window. The mirror stays bound to that pane session and repaints with it.

Both tab bars carry it. [[crates/scribe-client/src/titlebar.rs#TitlebarView]] emits `TitlebarEvent::MirrorTab` from [[crates/scribe-client/src/titlebar.rs#magnifier_icon]]'s control, which has its own tab stop between the tab and its close node. A lower region bar shows the same mark through a GPUI group hover, and while the keyboard is on its own tab stop. Both reach [[crates/scribe-client/src/mirror_window.rs#TerminalView#open_tab_mirror]], which resolves the tab's focused pane through [[crates/scribe-client/src/pane_shell.rs#PaneShell#tab_focused_session]] once and never retargets it, opens a window centred on the source window's live rect, and records it. Several mirrors may be open at once.

A mirror opens at the size the user last resized one to, or at 60% of the source window before any resize, never under 360x220 and never larger than the display it opens on. [[crates/scribe-client/src/mirror_window.rs#MirrorView]] observes its window bounds and hands every report that is not the size it opened at to [[crates/scribe-client/src/mirror_size.rs]], skipping maximized, fullscreen, and tiled states because that size is the compositor's. The size is shared by every window in the process and written to `mirror_state.toml` under the flavor's state root, at most once per 400 ms of a drag-resize, from a detached task so closing the mirror cannot drop the write. The position is deliberately not remembered: a mirror always opens centred over the window that opened it, shifted only as far as needed to stay on that display.

A mirror is a second rendering of the pane's published grid, not a second attachment. The server lets one connection attach a window's sessions and a second one would be refused, so [[crates/scribe-client/src/mirror_window.rs#MirrorView]] reads the source view's [[crates/scribe-client/src/terminal.rs#PaneFrame]] directly and paints it with the source's font, palette, and opacity. It observes the source view for repaints, and [[crates/scribe-client/src/main.rs#TerminalView#capture_pane_frames]] counts every mirrored session as placed in the redraw signal's visible set, so output from a tab hidden behind another one still wakes the frame that repaints its mirror.

The PTY keeps the size the tab gave it, because one program can only draw for one size. The mirror instead re-wraps the tab's visible screen onto its own cells ([[crates/scribe-client/src/mirror_window.rs#rewrap]]): soft-wrapped rows are joined, trailing padding and blank rows below the cursor are dropped, and lines are re-chunked at the mirror's width with the cursor carried along. A mirror with more rows than the tab fills from the scrollback just above the tab's screen, as a taller terminal would: it asks the pane through [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#set_history_rows]] to publish that many rows (scaled up when the mirror is wider, since joined rows shrink) with every snapshot in [[crates/scribe-client/src/terminal.rs#PaneFrame]], and the request is dropped once no mirror shows the session. While nothing scrolls, those rows are reused from the previous snapshot under the rule in [[client#GPUI Client Spike#Per-Pane Grids And Sizing#Pane-grid cached-view decision]]. A scroll rereads them all, about 0.1 ms for 100 rows of 200 columns: absolute rows cannot tell a history that was cleared and refilled between two snapshots from the one it replaced. Without the request a tall mirror painted the tab's screen at the top and left the rest blank. A program that laid out to the tab's width itself (Claude Code's input box, for example) re-wraps raggedly when the mirror is narrower. On the alternate screen, re-wrapping would scramble a full-screen program, so the grid keeps the tab's cells and the font is scaled to fit. Selection, links, find, terminal images, mouse input, and IME are not mirrored.

The wheel scrolls a mirror through the pane's whole buffer, not just the rows the tab shows. The first step back reads every scrollback and live-screen line once through [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#buffer_rows]], wherever the tab itself is scrolled, and re-wraps it at the mirror's width. The view then holds still while the tab keeps printing, and the strip's title says it is scrolled back. Wheeling back to the bottom, typing into the mirror, or the pane entering the alternate screen resumes the live view. Reading the buffer once instead of publishing it with every snapshot keeps a deep scroll from costing the tab a full scrollback copy per frame.

On the alternate screen the terminal holds no history, because a full-screen program (Pi's fullscreen TUI, `less`, an editor) keeps its own and redraws it. There the mirror's wheel goes to the program the way the tab's would, through [[crates/scribe-client/src/main.rs#TerminalView#wheel_to_program]]: a button 64 / 65 report when the program tracks the mouse, cursor keys under alternate scroll. A report names the tab cell under the pointer, mapped back through the mirror's font-scaled grid and clamped onto the tab's size. That wheel is the only mouse input a mirror forwards. Clicks and motion still are not mirrored. The first cut sent nothing here, so a mirror of a fullscreen Pi session could not scroll at all.

A scaled copy is still only the tab's screen, so an alternate-screen mirror also asks the session's program to render the mirror itself ([[server#Tab Mirror Streams]]). Whenever the frame is on the alternate screen, [[crates/scribe-client/src/mirror_window.rs#MirrorView#set_viewport]] sends `MirrorViewport` with the mirror's own cell grid (and again on every resize or zoom step), and `MirrorClose` when the mirror leaves the alternate screen or is dropped. Frames the program streams back arrive as `MirrorOutput` and are parsed by the IPC reader into a display-only terminal per session ([[crates/scribe-client/src/mirror_window.rs#feed_mirror_frame]], shared through [[crates/scribe-client/src/mirror_window.rs#MirrorFeeds]]), sized to the grid each frame names, because every frame after a size change is a full redraw. While a feed grid at the asked size is live the mirror paints it at its own cells, with the cursor the frames placed; until the first frame arrives, when the program has no stream (any program other than Pi's fullscreen UI today), or after the server reports the feed lost, the mirror paints the scaled copy as before, so nothing is ever blank. A fed mirror's wheel becomes `MirrorScroll`, since the program owns that viewport's scroll position; the tab's own scroll never moves. Only the window that owns the session may open a feed, which the server enforces.

The mirror has its own zoom. The bound zoom chords (`ZoomIn`, `ZoomOut`, `ZoomReset`) typed into a mirror step [[crates/scribe-client/src/mirror_window.rs#MirrorView#zoomed]], a font step applied over the tab's font, instead of reaching the tab; it changes the mirror's cell count, which a fed program re-lays out for, and which the re-wrap path simply re-chunks onto. Pi's own `tuiMode: fullscreen` is where this shows more text than the tab; in regular mode Pi scrolls in the terminal's own buffer and the re-wrap path already does.

Keystrokes typed into a mirror go to its session through [[crates/scribe-client/src/mirror_window.rs#TerminalView#mirror_key_down]], encoded with that session's own negotiated keyboard mode. The Ctrl+Z guard for AI-launched sessions applies there too. A key release follows its press there as it does in the terminal window: each mirror keeps its own [[crates/scribe-client/src/key_router.rs#ForwardedPresses]], so a release is forwarded only for a key whose press went through the encoder, never for a bound chord or the guarded Ctrl+Z. Fixed terminal-shortcut bytes still reach the session, but bound layout and overlay chords are dropped, because they act on the source window's panes and tabs. The exceptions are paste, which is routed to the mirror's session through the same confirmation gate (which holds the target until the gate answers), and the zoom chords above.

The mirror draws its own minimal chrome instead of the window manager's titlebar. It opens with `WindowDecorations::Client`, and [[crates/scribe-client/src/mirror_window.rs#MirrorView]] renders one card in the pane's own background: a 22px strip holding the dim tab title, the pin switch, and a close button, over the grid. Under client decorations the card wears the pane divider as a 1px outline with the pane card's 8px radius, and the window keeps a transparent resize gutter on each untiled side. It reuses the settings window's edge hit-testing ([[crates/scribe-client/src/settings/window.rs#resize_edge]], [[crates/scribe-client/src/settings/window.rs#resize_cursor_overlay]]), which hands a press there to `Window::start_window_resize`. A left press anywhere on the strip outside its controls arms a move, and the first motion with the button held calls `Window::start_window_move`, the same press-arm-move the settings titlebar uses because both Linux backends ignore `WindowControlArea::Drag`. X11 without a compositor refuses client decorations, so there the window manager's frame stays, the gutter and outline are dropped, and the strip simply sits at the top of the client area.

A mirror is kept on top by default. On X11 the window opens as a normal window with `_NET_WM_STATE_ABOVE` asserted through [[crates/scribe-client/src/monitor.rs#set_always_on_top]] at map time, then checked and re-sent every 100 ms (for up to 3 s) until the window manager reports it, because a request sent before the window is managed is silently dropped. The pin switch in its chrome strip removes or restores that state. Wayland has no always-on-top protocol and GPUI fixes a macOS window's level at creation, so there the mirror opens as GPUI's `Floating` kind above its parent and shows no switch. A mirror closes itself when its session leaves the source window (closed, exited, or moved to another window) and when the source view is released, so a mirror never outlives the terminal window that owns its session. Whether the session is still open is read from the reader's tab strip ([[crates/scribe-client/src/tab_session.rs#TabSessions#workspace_of]]), which drops the session before the repaint its exit requests, and not from whether its grid exists: a late output or prompt-mark batch for an exited session recreates its grid through the drain's creating lookup, which kept a mirror of an exited split pane open showing its last screen.

The mirror's render reads the source view, and GPUI records the window that last drew while reading an entity as that entity's current window. While a mirror is open the source view's current window is therefore the mirror's, and anything addressed through it (`update_in`, `observe_in`, `defer_in`) lands in the mirror window. [[crates/scribe-client/src/main.rs#drive_window_lifecycle]] is the one such caller and now holds its own window's handle: resolved through the view it verified the mirror's geometry each tick and, on a tab close that emptied the window, removed the mirror instead of the window and then stopped ticking, leaving an empty window that never closed.

### Context suffix bands and suppression

Verifies  returns `None` below the warn threshold, the warn color at the threshold, the danger color above the danger threshold, and `None` while the session is pulsing so it never competes with the attention pulse.

### Multi-workspace pills cover unnamed and zero-tab regions

Verifies pill data preserves named labels and configured accents, gives unnamed multi-region workspaces a neutral label and muted accent, and retains standalone top and lower-bar pills without tabs. Single-workspace unnamed chrome remains pill-free.

### Drag reorder resolves the target slot

Verifies  walks tab edges to the hovered slot, clamps below the first and past the last tab, and treats an empty tab list as a no-op.

### Column-to-pixel conversion saturates

Verifies  converts small counts exactly and saturates at `u16::MAX` for pathological inputs, keeping the strict cast lints satisfied without an `as` cast.

### Painted tab boxes read the frame that painted them

Verifies the titlebar's painted-tab store, read after a tab opens ahead of the open one and the frame that lays it out, holds that frame's moved box.

That is the same box the titlebar's own drag geometry reads, so a bridge painted from it always matches its card.

### Selecting a tab activates it and emits

Verifies  marks the chosen tab active, clears the others, and emits `TitlebarEvent::SelectTab` with the activation source.

### Closing a tab removes it and reactivates

Verifies  removes the tab, keeps exactly one tab active when the active tab is closed, and emits `TitlebarEvent::CloseTab`.

### Drag reorder moves the tab and emits

Verifies a `begin_drag`/`update_drag`/`end_drag` sequence on  moves the dragged tab to the hovered slot and emits `TitlebarEvent::ReorderTab`.

### A drag arm without reordering still selects

Verifies `end_drag` with `click_swallowed` set selects the pressed tab when the drag never reordered: GPUI's drag engages after ~2 px of pressed travel and cancels the element click, so a jittered real-mouse click must still activate on release.

### Slot swaps track the dragged tab's centre

Verifies a swap requires the dragged tab's centre to cross into the neighbour's slot: a grab near the tab's edge does not swap the moment the cursor enters the neighbour, so slots cannot thrash near a boundary.

### A drag reorders within its workspace group only

Verifies a drag in a two-group strip (two side-by-side top regions) clamps the reorder target to the dragged tab's own group.

An update inside the first group past its second slot swaps once; a later update far into the second group's run freezes the slot there, so one in-group `ReorderTab` is emitted and the second group's tabs stay where they were.

### A drag survives leaving the tab strip

Verifies drag updates far past the strip's end or below its band keep the drag live and leave the slot where it was, since only a pointer inside the bar reorders.

### Release outside the strip commits the reorder

Verifies ending a drag after the pointer wanders out of the titlebar band clears the drag state and keeps the reorders committed while dragging — the `on_mouse_up_out` path in the rendered titlebar.

### A drag that left its bar does not select

Verifies a drag carried out of its own group bar and released without reordering emits no `SelectTab`: it was aimed at another section, and selecting it switched the source section onto the tab just before the move took it away.

### Out-of-range interactions are no-ops

Verifies that select, close, and begin-drag on out-of-range indices leave the tab list unchanged and emit no events, so stray hit targets cannot corrupt state.

### Tab tear-out arms past the window edge

Verifies a tab drag arms tear-out once the pointer leaves the window, or sits in its 8px left, right, or bottom band, but never in the top band (the tab strip itself) or over a tab bar.

An armed drag holds until the pointer is strictly more than 24px inside, and a bar under the pointer disarms it at once.

### Accessibility IDs survive tab reordering

Verifies titlebar tabs keep unique session-backed accessibility IDs when drag reordering changes their visual positions.

[[crates/scribe-client/src/titlebar.rs#TitlebarView#sync_tab_focus]] also preserves keyboard focus by session when the strip changes without a pointer gesture. The regrouping regression moves a tab to a new slot and verifies that its close button keeps the same focus handle.

## GPUI AI Indicator

The GPUI rebuild ports the winit client's per-session AI state machine so pulsing pane borders, tab indicators, and the context store behave identically across the cutover. The state machine is pure and covered by `#[gpui::test]`.

The tracker retains the legacy AI state semantics with visible-only, elapsed-time scheduling. It keeps the Layer-1 pulse envelope (attention states pulse for a bounded window from entry; `Processing` pulses only while alive, re-armed by state edges and PTY output via ) so a hung AI stops pinning the redraw loop (), the Layer-2 wall-clock  that removes a dead `Processing` state entirely, the keystroke-driven , and the workspace-level priority aggregation (, `PermissionPrompt > WaitingForInput > IdlePrompt > Error > WaitingForBackground > Processing`).
A live agent legitimately re-arms the pulse for as long as it works, so the
redraw loop staying hot is by design; what keeps those frames affordable is
that terminal bases and expensive chrome can reuse their prepared subtrees. See
[[client#Beads Board CLI Data Source#Cached strip painting]].

The context-window percent is stored independently of the visible state () so it survives every state-pruning path; the pulse-suppression predicate () is the `pulsing` argument for the tab suffix banding that now lives in . The pulsing border is one rounded 1px outline laid over the pane card's padding box in the aggregated colour ([[crates/scribe-client/src/main.rs#ai_pane_border]]), inset by the card's own hairline and rounded to the card radius less that hairline so it follows the corner curve. It replaced four straight strips: the card clips its children to its rounded corners, so each strip lost its ends there and the top edge floated clear of the sides, and the 2px strips read heavier than the card's own border.

A pane whose open tab or pinned board sits flush with its side has that top corner squared by the bridge's cap ([[crates/scribe-client/src/main.rs#paint_tab_bridge]]), which paints after the panes and covers the corner the outline drew. [[crates/scribe-client/src/main.rs#BridgePaint]] therefore carries the region's AI colour, kept per frame in `TerminalView::ai_borders` by [[crates/scribe-client/src/main.rs#TerminalView#workspace_ai_borders]], and the cap paints the border's corner again as a square: its top row along the cap's top and its side one card border inside the cap's outlined side. Without this the border broke at every squared corner, the top edge stopping a radius short of the side. `AiStateChanged`/`AiStateCleared` are verified by the visual-E2E harness.

 supplies each tab's indicator and context suffix, while  aggregates and paints each workspace border. Config reloads reconfigure the shared tracker, so active tab dots and pane borders immediately use the latest per-state signal colors. The redraw deadlines and lifecycle checks advance elapsed time and clear stale processing; PTY output re-arms liveness and encoded keystrokes clear attention states.

### Provider toggle gates the indicator

Verifies  returns `None` for a provider disabled in `TerminalConfig`, so a toggled-off tool shows no indicator.

### Config reload updates active indicator colors

Verifies a live config reload updates both `tab_indicator_color` and `workspace_border_color` for an already-active state, so saved signal-color changes repaint both surfaces without a restart or new hook edge.

### Provider memory survives clears

Verifies a Codex session is remembered as a Codex provider (not Claude) so provider-aware clipboard cleanup never mistakes it for Claude Code.

### Processing pulse rests after idle window

Verifies Processing rests after its idle window, hidden states schedule no frames, and zero-period or reduced-motion indicators stay static.

### Activity re-arms the processing pulse

Verifies fresh PTY output via  re-arms a rested `Processing` pulse, which rests again after renewed silence.

### A state edge re-arms the pulse

Verifies a repeated `Processing` state edge (an `update`) is treated as a sign of life and re-arms a rested pulse.

### Attention pulse rests after its window

Verifies an attention state (`WaitingForInput`) pulses for a bounded window measured from entry, then rests without being extended by later activity.

### Stale processing is cleared

Verifies  removes a `Processing` state with no liveness for `STALE_PROCESSING_CLEAR`, while preserving provider memory for clipboard cleanup.

### Fresh processing is not cleared

Verifies a just-updated `Processing` state is not treated as stale and stays tracked.

### Only processing is hard-cleared

Verifies an idle attention state is never hard-cleared by  — it must persist until the human acts.

### Activity re-arms the stale-clear timer

Verifies  resets the wall-clock staleness timer so a sign of life before the prune spares the state.

### Workspace border takes the highest-priority state

Verifies  aggregates several sessions to the highest-priority state's colour (`PermissionPrompt` over `WaitingForInput` and `Processing`).

The same check covers animation eligibility: a static winning border suppresses lower-priority pulses in its workspace, another visible workspace can animate, and static error expiry survives a long parked-clock wrap.

### Border colour drops decayed sessions

Verifies  returns `None` when no tracked session drives a border.

### Context survives the stale-processing clear

Verifies  still returns the percent after a stale-`Processing` clear removes the visible state.

### Context suffix suppressed during attention pulse

Verifies  is true for `PermissionPrompt`/`WaitingForInput` and false for `Processing`, so the tab suffix yields to a pulsing attention state.

### Conversation change wipes the context

Verifies  drops the stored percent so a new conversation does not show the prior window's usage.

### Session removal drops the context

Verifies  clears the stored context percent for a closed session.

## GPUI CI Run Bar

The GPUI client renders server-owned GitHub Actions state inside each matching workspace region. A collapsed band starts at 40px and grows when its workflow cells wrap.

[[crates/scribe-client/src/ci_bar.rs#CiRunBars#apply]] stores full replacements by trusted repository root and head through [[crates/scribe-common/src/protocol/ci.rs#show_ci_head]], the function the server applies to the view it owns, and a `Cleared` delta removes only the head it names. The server sends that `Cleared` itself once a finished head has been on show for its stated time ([[server#Server#Sessions#GitHub Actions Tracking#Shown heads]]), so a band that passed leaves after ten minutes and one that failed after a day without anyone dismissing it. [[crates/scribe-client/src/ci_bar.rs#CiRunBars#retire]] applies the same lifetime to what the window holds each time [[crates/scribe-client/src/main.rs#TerminalView#sync_ci_run_strips]] runs, for the band whose `Cleared` cannot come because the server that would have sent it was replaced. One root holds up to [[crates/scribe-common/src/protocol/ci.rs#MAX_CI_TRACKED_HEADS]] snapshots, newest first: a new head retires that root's finished heads but never a run still going, so branches running at the same time stack instead of replacing each other. A refresh of a tracked head updates it in place without reordering, and retiring a head drops its cached detail. [[crates/scribe-client/src/ci_bar.rs#CiBarModel#build]] renders up to six workflows without fetching job detail. For longer lists it shows the first five active or failed workflows, or the first five overall if none qualify. A `+N more` cell counts all hidden workflows.

Every aggregate state pairs a glyph with a word. Running cells also use a square live mark, full-strength text, and an indeterminate shimmer; queued cells use a dashed track. Terminal and stale models disable repeating motion, and GPUI's shared animation policy freezes all motion when configured off.

### Cells wrap onto extra rows

The collapsed cell cluster is a grid, not a single flex row: a run with more workflows than its region is wide grows the band by 28px per extra row instead of overlapping names and tracks.

[[crates/scribe-client/src/ci_bar.rs#measure_layout]] shapes labels in the configured terminal font at their rendered sizes, rather than requesting a generic `monospace` face. It subtracts band padding, gaps, state and metadata from the region width, including either the owner's open/dismiss controls or the viewer's read-only chip. The branch label truncates at 160px; its SHA and elapsed suffix remain separate.

[[crates/scribe-client/src/ci_bar.rs#CiBandLayout#fit]] uses the longest visible cell name plus an 11px live-mark allowance to choose a preferred slot width, clamped between 72px and 200px. That width determines how many columns fit, not a maximum rendered column width. Cells then share equal-width grid columns across the fewest rows needed, balancing six cells as three and three when four columns would fit. Names truncate within their columns. [[crates/scribe-client/src/ci_bar.rs#CiBarModel#slots]] counts the `+N more` counter as its own slot; zero available width still yields one column, and an empty model retains one row.

[[crates/scribe-client/src/main.rs#TerminalView#sync_ci_run_strips]] builds the collapsed model and any expanded trace once per repository and head per frame. Regions sharing a head reuse those models but measure their own widths. [[crates/scribe-client/src/main.rs#CiBandFrame]] retains the models and each region's layout. Reservation and [[crates/scribe-client/src/main.rs#TerminalView#render_ci_run_bars]] consume that same frame, so they agree on row count as region widths or labels change. [[crates/scribe-client/src/ci_bar.rs#CiBandLayout#height]] yields 40px for one row plus 28px for each additional row.

### Region placement and reflow

Each band spans only its repository-owning region, below that region's title or tab chrome and above its panes. A region tracking several heads stacks their bands, newest on top.

[[crates/scribe-client/src/main.rs#TerminalView#sync_ci_run_strips]] reserves the sum of each region's measured collapsed heights and any expanded panels, capped to preserve three terminal text rows. [[crates/scribe-client/src/pane_shell.rs#PaneShell#ci_rect]] budgets visible header and panel space after tab chrome and the terminal floor. Painting and pane geometry use the same clipped area. Width changes that alter wrapping therefore update the owning region's PTY sizes without reserving space in neighboring regions.

The band sits above a pinned Beads board when both are visible. Its bottom hairline uses the owning workspace accent at 28% alpha — a quiet ownership mark rather than a highlighted edge — except failure and stale replace it with their semantic theme colors at full strength.

### Expanded job trace

Pointer, Enter, or Space toggles an accessible trace panel below the collapsed
band's measured grid, whether its cells occupy one row or several.

The button exposes its expanded state and label through GPUI accessibility,
while owner open/dismiss buttons stop propagation and keep their original
behavior.

[[crates/scribe-client/src/ci_bar.rs#CiTraceModel#build]] positions every job
against one minute-labeled axis, with a job/workflow column at left and elapsed
time at right. Passed, running, and queued rows pair glyphs and words with
their colors; queued bars are dashed. A running bar's edge uses the same 1.2s
breathing cadence as the collapsed live mark, and stale or globally disabled
animation freezes it.

[[crates/scribe-client/src/main.rs#ci_trace_model]] builds detail only for an
expanded band. For stale runs it uses the latest workflow update timestamp,
falling back to the current time only when no workflow supplies one.

The trace uses at most six time intervals, even on multi-hour runs. A virtual list builds only visible job rows. The region budgets headers first and scrolls jobs within the space above three terminal rows. If the headers and one job row cannot fit, the whole stack scrolls. A permanent failure replaces loading with a retry hint. [[crates/scribe-client/src/pane_shell.rs#PaneShell#set_ci_strips]] reserves this space only inside the owning region.
Closing the panel returns its space while retaining the wrapped collapsed band.

### Demand-driven job data

Job and step demand exists only while a capable visible window keeps its panel
open.

[[crates/scribe-client/src/main.rs#TerminalView#toggle_ci_trace]] changes expansion per region. The window sends [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#set_ci_run_details_interest]] once per distinct visible root/head and closes it after the last panel disappears. Reconnect replaces cached heads and restores demand after initial replay. Owning and read-only windows render
and request the same panel; only the owner's browser and dismissal controls
remain local-only.

Incoming detail is cached only when its head matches the visible run, and jobs from superseded run IDs are discarded. A closed
panel paints no trace, retains collapsed rendering unchanged, and owns no
server demand.

### Local owner actions

Only an owning client connected to its local server receives open and dismiss controls; local share joins, LAN clients, and remote clients render a read-only viewer chip.

Both owner controls are stable keyboard tab stops with visible focus and Enter/Space activation. Their GPUI element identities and focus handles include the full workspace UUID and the band's head SHA, so neither separate regions nor bands stacked in one region can alias interaction state.

Open builds `https://github.com/{repository}/actions/runs/{run_id}` from the server-trusted repository and preferred workflow run, then uses the existing host browser helper. Dismiss sends the visible repository root and head through [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#dismiss_ci_run]]; the band remains until the server synchronizes a matching clear.

## GPUI Prompt Bar

The GPUI rebuild ports the winit prompt bar's display-independent logic — elapsed-timer formatting with freeze-on-AI-stop, the segmented context meter, the `#N` count, strip height, and truncation — and lowers the visuals onto a GPUI flex strip.

 turns a  snapshot into a pure  (first/latest rows, count, elapsed, optional meter);  lowers it onto div rows (timer on row 1 with count/context on row 2 in the two-prompt state, everything on row 1 otherwise, plus the hover dismiss overlay). Each fixed-height row paints only the prompt's first logical line, including CRLF input, while retaining the complete prompt for hover reveal, notifications, and restore. Its prompt-text child fills and centers inside the fixed row before truncation, so a large `terminal.prompt_bar_font_size` cannot paint the text above a bottom-positioned strip while the icon and timer stay inside it. The elapsed timer is computed by , which freezes at `latest_prompt_finished_at` when the AI stops and clamps a backwards wall clock; the reference clock is threaded in so the freeze is `#[gpui::test]`-verifiable without a live window.  gates the hover tooltip and  sizes the strip. The rendered strip is a visual-E2E surface.

The strip is per-pane chrome, matching the winit client: [[crates/scribe-client/src/main.rs#TerminalView#compose_pane_content]] stacks it inside the pane that runs the AI session — above or below that pane's grid per `terminal.prompt_bar_position` (default Top) — so it never spans neighbouring panes or regions. It is also per-tab: the model is keyed by the pane placement's *shown* session, so switching tabs inside a region swaps the bar with the tab, and a hidden AI tab keeps its prompt history for when it is shown again. [[crates/scribe-client/src/main.rs#TerminalView#publish_pane_sizes]] subtracts [[crates/scribe-client/src/main.rs#TerminalView#pane_prompt_bar_height]] from that pane's rect before deriving the PTY grid, and the render pass republishes pane sizes every frame (idempotent per session) because a prompt arriving or clearing changes one pane's strip height without moving the grid band the probe watches. A tab switch adopts the incoming session before [[crates/scribe-client/src/main.rs#TerminalView#stream_session]] resolves [[crates/scribe-client/src/main.rs#TerminalView#placed_pane_size]], so its first attach replay already reserves that tab's strip rather than briefly using the outgoing tab's row count.

The meter text itself comes from  so the prompt bar, the tab suffix, and the E2E assertions share one spelling;  colors it by the configured band and falls back to the bar's text color when a band hex fails to parse, degrading the color rather than hiding the percentage.

Both the reserved and the painted height come from one [[crates/scribe-client/src/prompt_bar.rs#PromptBarMetrics]], resolved per frame by [[crates/scribe-client/src/main.rs#TerminalView#prompt_bar_metrics]] from the live `GridFont` plus the optional `terminal.prompt_bar_font_size` override. Unset, the strip's glyph size *is* the grid's, so an `appearance.font_size` edit and a zoom step both carry the strip along instead of leaving it at a fixed 12px beside larger terminal text; set, the override scales the grid's row height and advance width by the same ratio so the row padding and the truncation measure stay proportional. The metrics also carry the grid's own font family, and both the strip and its hover reveal paint in it: the advance width is that face's, so painting in any other would clip at a width the truncation measure never saw, and GPUI has no generic `monospace` to fall back on (scribe-o9r8). Handing the one value to both [[crates/scribe-client/src/prompt_bar.rs#prompt_bar_height]] and [[crates/scribe-client/src/prompt_bar.rs#render]] is what keeps the band the pane reserves identical to the band it paints — a drift there sizes the PTY grid against rows that are not on screen.

### Hover, reveal, and dismissal

Hovering a prompt row instantly reveals its full text, tints that row, and puts the dismiss control in the strip's left lane; clicking it takes the bar down for that pane.

The renderer owns the visuals and the view owns the state, the split [[crates/scribe-client/src/status_bar.rs#StatusBarActions]] already uses: [[crates/scribe-client/src/main.rs#TerminalView#prompt_bar_actions]] builds a [[crates/scribe-client/src/prompt_bar.rs#PromptBarActions]] carrying the pointed-at target in and the listeners back out. Hover lives in [[crates/scribe-client/src/main.rs#PointerState]] as a `(session, target)` pair, so a split window tints exactly one pane's strip, and a leave only clears the hover it names — GPUI does not order the old row's leave before the new row's enter, and clearing blind would drop the fresh hover as the pointer slides between rows. Each strip takes a session-derived element id so two panes never share GPUI's hover or tooltip state.

The reveal is a GPUI tooltip with [[crates/scribe-client/src/prompt_bar.rs#PromptTooltip]] as its view and its show delay set to zero: the default half-second delay reads as a hint arriving late rather than as the row expanding. Only a clipped row gets one — [[crates/scribe-client/src/prompt_bar.rs#is_prompt_truncated]] measures the displayed first line against the painted strip width and the strip's own advance width (`PromptBarMetrics::cell_width`, scaled by the same override ratio as the row height). Any omitted newline suffix also counts as clipping, even when the first line fits, so hover can reveal the complete prompt.

[[crates/scribe-client/src/prompt_bar.rs#dismiss_overlay]] is built only while the strip is hovered, and it sits inside row 1's own hitbox, so pointing at the `×` keeps that row hovered and the overlay stays up long enough to click. The click routes to [[crates/scribe-client/src/main.rs#TerminalView#dismiss_prompt_bar]], which sets `PromptBarData::dismissed`; [[crates/scribe-client/src/main.rs#AiChrome#visible_prompts]] is the single gate both [[crates/scribe-client/src/main.rs#TerminalView#prompt_model_for]] and [[crates/scribe-client/src/main.rs#TerminalView#pane_prompt_bar_height]] read, so the strip stops painting and stops reserving rows in the same frame and the redraw hands them back to the PTY grid. The flag rides on the prompt record, so it lifts exactly where the record does — [[crates/scribe-client/src/main.rs#AiChrome#note_conversation]] retiring the history on a conversation switch, or [[crates/scribe-client/src/main.rs#AiChrome#forget]] dropping it when the provider or the session exits. That is the legacy boundary: dismissed for the rest of the conversation, back for the next one. A restored pane starts undismissed, because the gesture is not carried in the launch record.

### Live AI wiring

The GPUI client feeds the bar from the IPC reader: `AiStateChanged`, `AiStateCleared`, and `PromptReceived` land in a shared AI chrome record that the view reads on every frame.

`AiStateChanged` updates an  (whose decoupled context store keeps the percentage alive across pulse pruning), `PromptReceived` appends to the pane's , and `AiStateCleared` plus `SessionExited` both route through [[crates/scribe-client/src/main.rs#AiChrome#forget]], dropping the tracker state, remembered provider, context percentage, and prompt history in one call. A Claude Code or Codex exit therefore takes down both the pane's prompt bar and the provider gate that permits split-scroll; neither survives as AI chrome in a plain shell tab. Each mutation bumps the redraw generation, so the strip repaints without polling. On render the view builds the model with a context indicator whenever the tracker holds a percentage — the prompt bar is the surface that always shows the Ok band — and separately pushes the warn-and-above tab suffix from  onto the active tab. A poisoned chrome mutex is dropped with a warning rather than propagated, because losing an indicator update must never tear down the reader and with it the pane's terminal output.

A state edge is also what stops the elapsed timer. [[crates/scribe-client/src/main.rs#AiChrome#note_prompt_progress]] stamps `latest_prompt_finished_at` with the edge's arrival instant the moment the state leaves `Processing` — to `IdlePrompt`, `WaitingForInput`, `PermissionPrompt`, or `Error` — and clears it on the way back in, so the strip shows the LLM's response duration instead of wall-clock time since the prompt; [[crates/scribe-client/src/main.rs#AiChrome#record_prompt]] clears it too, and the next turn starts live. `WaitingForBackground` counts as work and keeps the timer ticking, because the run resumes when the task finishes. The stamp is taken once per run rather than on every non-`Processing` edge, because an idle provider keeps emitting them and each one would push a frozen figure forward. The whole edge — conversation bookkeeping, freeze, tracker update — is one [[crates/scribe-client/src/main.rs#AiChrome#apply_state_change]] rather than a closure inside the reader, so it is exercisable without a live `ReaderCtx`: the freeze shipped broken because only the pure formatter was under test and nothing asserted that anything ever set the field.

### Elapsed formats span sec, minute, and hour bands

Verifies  renders `"X sec"` under a minute, `"Xm YYs"` under an hour, and `"Xh YYm"` beyond, with zero-padded trailing units.

### Elapsed timer tracks now until the AI stops

Verifies  advances with `now` while `latest_prompt_finished_at` is unset.

### Elapsed timer freezes when the AI stops

Verifies  holds at the prompt-to-finish duration once `latest_prompt_finished_at` is set, regardless of how far `now` advances.

### AI state edges freeze and resume the elapsed timer

Verifies the wiring that produces the frozen value, not just the formatter that renders it.

Driving [[crates/scribe-client/src/main.rs#AiChrome#apply_state_change]] with the edges one real turn emits leaves the label live while `Processing`, frozen at the prompt-to-finish figure once the AI stops, unmoved by the further idle edges an idle provider keeps sending, ticking again on the return to `Processing`, and still ticking through a `WaitingForBackground` edge. The assertions read the label off [[crates/scribe-client/src/prompt_bar.rs#build_model]] through [[crates/scribe-client/src/main.rs#AiChrome#visible_prompts]] — the pair the render pass itself uses — so a stamp that never reaches the strip fails the test.

### A new conversation retires the bar and the meter

Verifies that a state edge naming a different conversation drops the pane's prompt rows and the previous conversation's context percentage, while the new conversation's own first reading is kept.

The ordering inside [[crates/scribe-client/src/main.rs#AiChrome#apply_state_change]] is the whole point: the retirement runs before the tracker takes the edge, so a switching edge that already carries the new conversation's fill lands that fill rather than losing it. The server half of the same boundary is [[common#Common#AI State#A conversation switch breaks the metadata merge]] — without it the edge would arrive carrying the retired conversation's `context` and the clear would be undone in the same call.

### Elapsed clamps a backwards wall clock

Verifies  clamps to `0 sec` when `now` precedes the prompt timestamp (DST/NTP skew) rather than underflowing.

### No timer without a prompt timestamp

Verifies  returns `None` when no prompt timestamp is recorded, so nothing is drawn.

### Context meter fills and clamps

Verifies  fills the three-segment meter proportionally and clamps above 100%.

### Strip height tracks the prompt count

Verifies  is zero for no prompts or a non-positive cell height, one row for one prompt, and two rows plus a seam for two or more.

### Strip metrics follow the grid font

Verifies [[crates/scribe-client/src/prompt_bar.rs#PromptBarMetrics#resolve]] paints at the grid's own glyph size, row height, and advance width when `terminal.prompt_bar_font_size` is unset, and that an explicit size both wins and scales the row height and advance width by the same ratio.

### Model shows one row for one prompt, two for many

Verifies  emits only the first row for a single prompt and both rows (with the `#N` count) for multiple, and `None` for zero prompts.

### Multiline prompts paint one logical line and retain full text

Verifies LF and CRLF prompts use the same first-line display rule in first and latest rows while the model and session history retain the complete text for hover and restore.

### Truncation predicate gates the hover tooltip

Verifies  reports a short prompt as fitting a wide bar, a long prompt as overflowing a narrow one, and a multiline prompt as truncated even when its displayed first line has ample width.

### Dismissal hides the strip without losing the history

Verifies [[crates/scribe-client/src/main.rs#AiChrome#dismiss]] takes the pane out of [[crates/scribe-client/src/main.rs#AiChrome#visible_prompts]] — so nothing is painted and no rows are reserved — while the prompt record itself survives until [[crates/scribe-client/src/main.rs#AiChrome#forget]] clears it.

## GPUI Find Overlay

Find-in-scrollback is the client surface that is nothing but a server round trip: the client is display-only, so the scrollback being searched lives on the server and every settled query travels as `SearchRequest` and returns as `SearchResults`.

 is the overlay itself, a port of the winit  with its quad painter replaced by GPUI elements. It mounts inside the focused pane's grid slot ([[crates/scribe-client/src/main.rs#TerminalView#compose_pane_content]]) rather than the window root, and anchors a box to that pane's own top-right corner — the pane whose scrollback the query actually searches — as a single row: a `/query` field, a fixed-width inline `n/m` counter, and the three pointer controls (scribe-1mpq). It owns no session and no sink, so an edit — , ,  — clears the stale matches and schedules a `::QueryChanged` rather than searching anything. Clearing before the reply lands is deliberate: the grid must never contradict the query field, even for one frame.

The shell closes the loop. `::OpenFind` reaches  through the shared , so the find chord and the palette's "Find in Scrollback" row open the same surface; a query edit lands in , which lowers it onto  for the attached pane at . The reply is folded in by  on the IPC reader thread, which stores it in  behind the same kind of mutex the chrome and share stores use and bumps the repaint generation.  carries it across into the entity on the next redraw, and  drops any reply whose query the user has already typed past — a pause mid-word puts a second request in flight, and its predecessor's answer would otherwise highlight the wrong thing.

The edit itself is debounced by [[crates/scribe-client/src/search.rs#FIND_QUERY_DEBOUNCE|150 ms]] (spec 017 US8-2). Each keystroke restarts a timer held on the overlay entity, and only the surviving one emits, so a typed word costs one round trip instead of one per character — the server answers each from a full-scrollback snapshot that was tens of megabytes and a `Term`-lock hold per keystroke. The window is short enough to read as instant and long enough that no fluent typist ever sees an intermediate query leave. Dismissing retires the pending timer and, through [[crates/scribe-client/src/main.rs#TerminalView#close_find_overlay]], sends `SearchClosed` so the server drops the snapshot it was reusing; the theme-reload path that rebuilds open overlays goes through the same release rather than dropping the entity on the floor.

The query is a real single-line editor model: [[crates/scribe-client/src/search.rs#SingleLineEditor]] owns UTF-8 text, a grapheme-boundary caret byte index, and a normalized selection range. Typed and pasted text replaces the selection; Left/Right and Shift extend by grapheme, Home/End move to line edges, and Ctrl or Option movement/deletion uses `UnicodeSegmentation::unicode_word_indices` for Unicode-safe word starts across punctuation and underscores; Backspace/Delete never split a combining sequence or emoji family. [[crates/scribe-client/src/search.rs#find_editor_visual]] lowers that model onto a `StyledText` selection wash and a measured 2px caret. The caret blink belongs to the overlay entity itself, uses [[crates/scribe-client/src/search.rs#CURSOR_BLINK_INTERVAL|530 ms]], follows live `appearance.cursor_blink` reloads, and stops when the overlay entity is dropped.

While the overlay is up it owns the keyboard. [[crates/scribe-client/src/search.rs#find_input_action]] resolves Escape, Enter / Shift+Enter and Up/Down match cycling before the GUI edit table, then covers select-all, copy, cut, standard paste, configured copy/paste bindings, Shift+Insert, word and line motion, word deletion, and printable replacement. [[crates/scribe-client/src/main.rs#TerminalView#handle_find_overlay_key]] performs clipboard reads/writes directly against the local editor; find paste never enters the PTY paste-confirmation gate and every key remains consumed, so no edit chord or pasted byte can leak to the pane. Cycling the current match emits `FindOverlayEvent::MatchCycled` before it notifies the overlay, so keyboard and pointer controls reach one shell-side path. `TerminalView::scroll_focused_pane_to_current_find_match` reads the selected grid row and uses the pure `scroll_delta_to_current_match` helper to centre an off-viewport hit, then hands that `Scroll::Delta` to `scroll_session`; find therefore gets the same pane snapshot, split-scroll, scrollbar, and repaint bookkeeping as every other terminal scroll. The projection rebases the server's live-screen-relative rows by the display offset before calling `visible_highlights`, whose viewport-only contract remains unchanged, so the new viewport paints the current match rather than an unrelated live-screen row. GPUI's overlay notify still dirties the shell through the ancestor chain, so no second shell-level `cx.notify()` is needed.

That router ownership adds no focus state of its own. A palette, dialog or prompt can open over the row, so each paint tells the overlay whether [[crates/scribe-client/src/key_router.rs#TerminalView#keyboard_owner]] still names it, and the caret is hidden while it does not ([[crates/scribe-client/src/search.rs#FindOverlayView#set_owns_keyboard]]). [[crates/scribe-client/src/search.rs#FindOverlayColors]] always takes the theme's active tab text for typed input, muted tab text for the empty placeholder, and an opaque theme-accent 2px border; the active panel retains the [[crates/scribe-client/src/search.rs#FIND_OVERLAY_BG_ALPHA|98%]] opacity floor so it reads as the keyboard-owning surface rather than dim chrome.

The key table was the only way in until scribe-1mpq added three accessible pointer controls — previous, next, close — calling the same [[crates/scribe-client/src/search.rs#FindOverlayView#prev_match]] / [[crates/scribe-client/src/search.rs#FindOverlayView#next_match]] / [[crates/scribe-client/src/search.rs#FindOverlayView#dismiss]] the key table already drove, so a pointer-only user can cycle matches and close the overlay without knowing a single binding. Each control keeps `Role::Button`, `aria_label`, and `aria_description`, but [[crates/scribe-client/src/search.rs#find_control|find_control]] deliberately does not copy [[crates/scribe-client/src/ci_bar.rs#action_button|ci_bar::action_button]]'s `track_focus`, `focus_visible`, or Enter/Space `on_key_down`: scribe-1mpq shipped all three as unreachable dead code (click never focused the control, it was never a tab stop, and the key table consumes every key including Tab while find is up), so the row advertised a focus ring and a keyboard path nobody could reach. scribe-2yw1 replaced that with the pointer-affordance-plus-tooltip contract Zed's own find bar uses (`search/src/search_bar.rs:40-67` at this repo's pinned rev): a click focuses the overlay's own `focus_handle` — the query-field equivalent — instead of the button, and a `.tooltip()` per control names the keystroke that does the same thing ("Next match - Enter", "Previous match - Shift+Enter", "Close - Esc"). AccessKit's `Action::Click`, auto-registered by `on_click` regardless of tab order, still activates every control for assistive tech; WCAG 2.1.1's own normative note only requires an equivalent keyboard path to exist, not that every pointer target be focusable, and Escape/Enter/Shift+Enter/Up/Down already cover all three actions. Control geometry (size, gaps, padding, counter width) lives in named constants shared by [[crates/scribe-client/src/search.rs#find_control]] and its headless click tests. A narrow pane gives the box a zero minimum width and clips its right-aligned row, so only the query text gives way from the start edge while the fixed counter and three `flex_none` controls stay full-size and clickable. The backdrop's dismiss-on-any-click handler is gone with it: with an explicit close control and Escape both still working, swallowing every left click in the pane was only ever a cost — it turned a click meant to place a text selection under find into an unwanted dismiss instead. The box and each control stop propagation on the matching mouse-up too, not just the down (scribe-uu2y): the overlay paints inside the pane's own `grid_slot`, so an unswallowed release still resolves to a real cell, and [[crates/scribe-client/src/main.rs#TerminalView#forward_mouse_release]] cannot tell a leaked release from one whose press it actually forwarded — a mouse-tracking application would see a button go up that never went down. The rule stays local to the element that ate the press rather than teaching the grid release path to recognise the overlay, which would just be a second place to keep the pairing correct.

Highlighting runs through the cell-accurate paint path.  projects the server's absolute grid rows onto the painted viewport, dropping matches in scrollback instead of clamping them onto rows they do not occupy, and  folds the resulting  spans into the per-cell colours the paint resolve step already computes.  reproduces the winit rule: the current match takes the opaque accent with a luminance-chosen contrast foreground, and every other match blends the accent into its own background at 40% so it stays legible over coloured output.

## GPUI Overlays

The command palette and context menu are GPUI views. The palette sizes to its results, with a fixed search field and navigation hints above and below a scrollable list.

[[crates/scribe-client/src/command_palette.rs#CommandPaletteView]] uses one filtered list for rendering, navigation and activation. Keyboard movement scrolls the selection into view, including when it wraps past the first eight rows. Hover does not obscure the highlighted command. [[crates/scribe-client/src/command_palette.rs#CommandPaletteEntry#set_shortcut]] chooses the first parseable configured shortcut when the palette opens. Windows narrower than 460 pixels hide the keycaps to make room for command names.

The focused dialog exposes a search field and a list of options. The selected option is the active descendant for assistive technology. The footer shows the selection number and total count. A query with no results shows Clear search instead of navigation hints. [[crates/scribe-client/src/main.rs#TerminalView#handle_palette_key]] uses the same [[crates/scribe-client/src/search.rs#SingleLineEditor|single-line editor]] and clipboard bindings as Find, but Enter runs the selected command.

[[crates/scribe-client/src/context_menu.rs#ContextMenuView]] renders the right-click menu. [[crates/scribe-client/src/context_menu.rs#build_menu_items]] assembles Copy / Paste / Select All, then any detected URL, file, OSC 8 copy-address, and configured smart-selection actions. Copy requires a selection; OSC 8 takes precedence over heuristic URLs.

A right-press on any tab, in the titlebar or a lower region's bar, raises the same overlay with [[crates/scribe-client/src/context_menu.rs#tab_menu_items]] and never selects the tab. Its one row, Copy Tab Reference, writes the tab's `scribe://tab/` reference to the clipboard and pushes a "Copied tab reference" toast only when the write landed. Both menus mount through [[crates/scribe-client/src/main.rs#TerminalView#show_context_menu]], and a divider never leads a menu.

[[crates/scribe-client/src/main.rs#TerminalView#open_context_menu]] derives additional rows only from the cell under the pointer and matching configured rules. Blank grid without matching actions has exactly the three standard rows. Demo entries and test payloads must never be injected by the app; E2E tests supply their own data through real user inputs.

[[crates/scribe-client/src/main.rs#AnnotationDemo]] is the Ctrl+Shift+U visual-test seam for failed-link feedback, claimed only when the process is launched with `SCRIBE_VISUAL_TEST_SEAMS` truthy (see [[crates/scribe-client/src/keybindings.rs#TEST_SEAM_CHORDS]]); on an ordinary launch the chord reaches the terminal application. It cycles default, busy-row, clamped, and top-flip anchors by inserting the same per-pane annotation state the observed opener path uses; [[crates/scribe-client/src/link_feedback.rs#AnnotationLayout]] computes every placement and [[crates/scribe-client/src/terminal_element.rs#TerminalElement#with_annotation]] paints it. `tests/e2e/visual/overlays.sh` captures every state through the live renderer.

#### Overlay Chords Yield To Bindings

Surfaces with no `KeybindingsConfig` field of their own are opened from a fixed chord the shell hard-codes, and a hard-coded chord must never shadow a configured action.

 is that table — the close dialog and vi mode, plus the annotation demo and the demo clipboard dialog from [[crates/scribe-client/src/keybindings.rs#TEST_SEAM_CHORDS]] when the process was launched with `SCRIBE_VISUAL_TEST_SEAMS` truthy — and  resolves a keystroke against it *after*  has had first refusal, returning `None` whenever a binding claims the key. The precedence is load-bearing because  runs ahead of : a chord claimed there never reaches the binding dispatcher at all. During the rebuild the close dialog sat on `ctrl+shift+q`, the Linux default for `close_tab`, so the action was unreachable without a rebind. The dialog moved to `ctrl+shift+d`, and the precedence rule keeps any future collision — including one a user creates by rebinding onto an overlay chord — resolved in the user's favour.

### Overlay Action Routing

Both overlays emit their choice for the shell to run; the shell routes those events into the same dispatchers the keyboard uses, so a palette row and its bound chord always do the same thing.

[[crates/scribe-client/src/main.rs#TerminalView#execute_palette_action]] handles local connect, disconnect and move actions, and passes automation commands to the shared dispatcher. Most of those lower onto a  through  and are handed to  — literally the call the key path makes — so wiring a surface for one wires it for both. The three actions with no bindable chord are handled directly:  activates a stored profile and applies the config it returned through the normal reload path (rather than racing the file watcher against that write),  moves the tab selection onto a session, and the update dialog waits on the update surfaces. The lowering match is exhaustive, so a new automation action fails to compile instead of quietly becoming unroutable.

 ports the winit menu routing for the open/run group: heuristic URLs keep the silent scheme-allowlist drop of , an OSC 8 URI goes through  so an allowlisted scheme opens immediately and any other scheme first raises the disallowed-scheme confirmation (spec 009 FR-015), file rows open with the OS handler, and the smart-selection rows type into the attached pane, spawn a detached command, or open a login shell in a new tab. The pending URI is parked on the view while that modal is up so  can activate it verbatim on "Open Anyway".

Open Settings opens a separate top-level window. Remote commands use the [[client#GPUI Remote Tailnet Surface#GPUI remote connect picker|desktop connection flow]].

### Palette base entries and update row

Verifies  leads with "Open Settings" and ends with the remote-connect row, and that  appends the "Update Scribe to v{version}" row only when an update is available.

### Palette tab move rows

Verifies the tab-move rows lead with "Move tab to new window" and add one "Move tab to {region} in {window}" row per eligible sibling window, each carrying that window and region as its destination.

### Palette profile rows tag the active profile

Verifies  emits one "Switch Profile: {name}" row per profile and suffixes " (active)" onto the currently active profile, wiring each row to a `SwitchProfile` action.

### Palette query filters case-insensitively

A blank query keeps all commands. Case-insensitive phrase matches come first, followed by labels containing every query word in any order. Both groups retain command order.

### Palette typing and paste drive the filter

Typing and paste replace selected text or insert at the caret. Control characters are stripped. The test replaces a selected query and verifies that the first result matches the new text.

### Palette selection wraps and confirms an action

Selection wraps across all matches. Enter runs the highlighted action, including the last row beyond the initial viewport. Enter does nothing when the query matches no commands.

### Window Manager

The palette's `Window manager…` row turns it into a list of every window the local server holds, including windows this machine is not showing. Enter raises a window that is on screen and opens one that is not.

A window another device created from the [[client#Remote Control#Connect Picker|connect picker]] never had a local client, and a local client reopens unattached windows only during its startup handshake. Before this list such a window could not be reached from the owning machine while Scribe was running. One made while windows are shared now [[client#GPUI Overlays#Window Manager#Remote-created windows open here|opens here by itself]]; the list is how the rest are reached.

[[crates/scribe-client/src/window_manager.rs#window_place]] sorts each `WindowInfo` into one of four places. No protocol field says "a local client is attached", so it is derived: `participant_count` counts everyone and `participants` lists only other devices. A window this process hosts counts as open even when the server names a remote controller, because a window another device took over is still on screen offering reclaim.

| Place | Tag | Enter |
|---|---|---|
| The window asking | This window | closes the list |
| Shown on this machine | Open | raises it |
| Attached only by other devices, shared | Remote | opens it here alongside them |
| Attached only by another device, exclusive | Remote | takes control and opens it here |
| Sessions running, no client anywhere | Background | opens it here |

[[crates/scribe-client/src/window_manager.rs#window_entries]] builds the rows in that order, titled by workspace names, and ends with a New window row. A window with no named workspace is titled by the tab it shows when this process hosts it, and by its id otherwise, because the server's list carries no tab titles. The footer names what Enter does to the highlighted row, so taking control from another device never reads as "Run". [[crates/scribe-client/src/window_manager.rs#initial_selection]] starts on the first window that is not the one asking, as a window switcher does.

The list is the same [[crates/scribe-client/src/command_palette.rs#CommandPaletteView]] on its [[crates/scribe-client/src/command_palette.rs#PalettePage|Windows page]], so search, navigation and dismissal are the palette's. A query also matches a row's tag and device names. Escape closes the list rather than stepping back, as the connect picker does.

[[crates/scribe-client/src/main.rs#TerminalView#open_window_manager]] requests `ListWindows` at once and [[crates/scribe-client/src/main.rs#TerminalView#poll_window_list]] keeps polling while the list is open, whether or not `remote.enabled` is set. Opening the palette asks too, so the reply has landed before the row can be confirmed. [[crates/scribe-client/src/command_palette.rs#CommandPaletteView#refresh_entries]] folds each reply in without clearing the query, and the highlight follows its window rather than its index, even when that window's state changed. A click confirms the row it was pressed on, not whichever row holds that position when it lands. This window and its in-process siblings are always listed, even before the server has named them; a sibling still handshaking counts by the id it asked for, so it is raised rather than opened twice.

[[crates/scribe-client/src/main.rs#TerminalView#switch_to_window]] resolves the place again when a row is confirmed. A sibling in this process is activated through its GPUI handle. A window in another Scribe process, which is where restored windows live after a cold restart, is raised by a transient `DispatchAction` carrying `FocusSession`: with an explicit window the server routes it without checking the session, and a focus raises its window even when it names no tab. Any other window is opened by [[crates/scribe-client/src/main.rs#open_server_window]].

That claim sets `Hello.join_window`, so a window other devices share is joined instead of being answered with a different window ([[protocol#Remote Protocol#Local Share Join Intent]]). An exclusive window has one controller, so the claim is marked as a reclaim and carries `takeover`; the displaced device keeps its one-action reclaim.

Taking a window from another device is only ever done by a row that said so. Each row's action records whether it showed Take control, and a confirmation that would now need a takeover the row did not announce reopens the list with a notice instead. A held Enter never confirms, because the Enter that opens the list would otherwise run its highlighted row. A window opened this way ignores a saved minimized state or virtual desktop, since the user asked to see it now. Only the first handshake that reaches the wire joins: once claimed it is an ordinary local window, and a redial that still joined could seat the client beside its own dying connection, whose teardown ends the share. The opened window is the owning user's own view and keeps the owner's CI controls, unlike a `SCRIBE_JOIN_WINDOW` viewer. Once a local client holds a shared window it is that share's owner: killing the window or quitting Scribe ends the share for the other devices, while a device that had the window first keeps it if this client merely goes away ([[server#Remote Control#Sharing#When the owning machine's view goes]]).

A remote desktop window has no such row: its process is not connected to this machine's server, and the connect picker already lists the host's windows.

`tests/e2e/visual/window-manager.sh` drives every row through the real palette: see [[test#Test Harness#Visual E2E Tests#Window manager]].

#### Remote-created windows open here

When another device creates a window, the owning machine opens it too, so it is on screen here and in the restore snapshots. Without this a restart of the machine destroyed it, because nothing local had ever saved it.

Cold-restart restore replays only what a local client wrote down ([[client#GPUI Client Spike#Cold Restart Restore]]), and a window made from a remote session had no local client. [[crates/scribe-client/src/main.rs#TerminalView#adopt_remote_windows]] checks each `WindowList` reply once and opens every window [[crates/scribe-client/src/window_manager.rs#windows_to_adopt]] names through the same [[crates/scribe-client/src/main.rs#open_server_window]] claim the list uses. It runs only while `remote.enabled` is set, which is also what keeps the window-list poll going.

Only windows in a shared mode are opened. A window a device controls exclusively cannot be shown here without taking it, so it stays a **Remote** row for the user to take deliberately. A background window is not opened either: its own client may simply be reconnecting, and claiming it first would hand that client a different window.

Only the process that owns the terminal singleton adopts, so an owner and its restore children cannot each open the same window. Each window id is tried once per process, which stops a failed open from retrying every poll.

The opened window is passive until someone here uses it. A shared grid is the smallest attached view's ([[server#Remote Control#Sharing]]), so a window nobody is looking at would otherwise shrink the terminal of the person working remotely: until its first click, or the first time the user comes to it, [[crates/scribe-client/src/main.rs#TerminalView#publish_pane_sizes]] reports nothing for it and [[crates/scribe-client/src/main.rs#TerminalView#stream_session]] attaches with no grid. The second matters as much as the first: rebuilding the layout from the server's workspace tree attaches every visible pane, and a window a remote client made always has a tree. It also takes no keys in that state, so a window that appears under someone's hands cannot type into the remote user's shell: a passive window is a keyboard owner of its own ([[crates/scribe-client/src/key_router.rs#KeyboardOwner]], asked by presses and composed text alike), ranked above everything a local window can show, and it consumes both. Nor does the pointer moving or scrolling over it report to a program that tracks the mouse. Having sent no input, it does not take the remote user's copies either, though the owning machine is now the window's controller: they go to the machine being typed on ([[server#Sessions#Clipboard Gating#Who a request goes to]]).

It does not keep the focus it was given for appearing. The window that was active when it opened is activated again from [[crates/scribe-client/src/main.rs#TerminalView#on_activation]]. An activation within one second of opening is taken to be the window manager's, not the user's. The window that did the opening shows a toast naming the device.

From then on it is an ordinary local window. The local client is the share's owner, so quitting Scribe here ends the share for the other device, and Kill Window ends its sessions. Either way the other device is told which it was and is out of the window ([[client#Remote Control#Displaced and Lost Control#A share that ended]]). If this client crashes, is updated or loses its connection, the other device keeps working: it created the window, and only a view of it is gone ([[server#Remote Control#Sharing#When the owning machine's view goes]]).

`tests/e2e/visual/remote-window-adopt.sh` covers it: see [[test#Test Harness#Visual E2E Tests#Remote-created windows open here]].

#### A passive window takes no keys or composed text

A press, an IME commit and a mouse report in a window that opened on its own send nothing to the PTY. After the window is used, the same three arrive.

#### Only shared remote windows are adopted

Of this window, a sibling, a shared remote window, an exclusively controlled one and a background one, only the shared remote window is chosen, and not once this process hosts it.

#### Window places follow who is attached

Each place is derived from the reply's participant counts, including a shared window this machine also shows, a taken-over window still on screen here, two devices advertising one name, and a server that predates sharing.

#### Rows say where a window is and what Enter does

Rows are grouped by place and sorted by title within a group, with a tag, a detail line naming session count and devices, and the footer verb.

An unnamed window nobody hosts here is titled by its id. A fresh list highlights the first other window.

#### Unnamed windows take their shown tab's title

A window with no named workspace that this process hosts is titled by the tab it shows, cut to one line. A blank title falls back to the id, and a named window keeps its workspace names.

#### The palette reaches the window manager by any of its verbs

The row's label names only the noun, so its detail line carries the verbs: "switch window", "open window" and "take over" all find it. A window row is found by its tag as well as its title.

#### A refresh keeps the query and the highlighted window

A window arriving above the highlighted row leaves Enter pointing at the same window, typed text survives the refresh, a window whose state changed keeps the highlight, and one that goes away leaves the highlight in range.

### Context menu head reflects selection state

Verifies  always leads with Copy / Paste / Select All and enables Copy only when a selection exists.

### Context menu OSC 8 precedence and copy entry

Verifies an OSC 8 URI takes "Open URL" precedence over a heuristic URL (via `OpenOsc8Url`) and appends a "Copy hyperlink address" row, while a heuristic-only right-click keeps the plain `OpenUrl` row and no copy entry (spec 009 FR-003 / FR-007).

### Context menu appends smart-selection actions

Verifies  drops actions with an empty expanded parameter and that surviving smart actions append after the file entry.

### Tab context menu copies the tab reference

Verifies [[crates/scribe-client/src/context_menu.rs#tab_menu_items]] offers exactly one enabled Copy Tab Reference row carrying the right-clicked tab's session.

### Context menu click dispatches or dismisses

Verifies  emits an enabled row's action, that a disabled row is a no-op, and that  emits `Dismissed`.

### Failed-link annotation demo cycle

Verifies [[crates/scribe-client/src/main.rs#AnnotationDemo]] advances through the four placement states, while the visual E2E captures their real per-pane paint inputs.

## GPUI Dialogs

The GPUI rebuild ports the winit client's five GPU-painted modals into display-independent state models plus one generic  entity, replacing the winit `CellInstance` quad painters and pixel hit-testing with GPUI flex layout and `on_click` listeners.

Each modal is one variant of  —  (quit / kill / cancel, warning about active sessions),  (install-available live-reload plus the restart-required helper cold-restart, built by  / ),  (the spec-011 risky-paste gate),  (the OSC 52 four-button policy prompt), and  (the spec-009 OSC 8 out-of-allowlist prompt). Every model lowers to a  (title, body lines, tone-tagged buttons, focused index) so parity is asserted without a live window, and keeps the winit **safe default focus** — Cancel / Later / Deny once — so  on an unexpected prompt never performs the risky action.

 renders any spec onto a dimmed backdrop and a rounded, drop-shadowed box with a centred title, body, separator rule, and a button row whose accent / warm-red-destructive / green-granting / subtle tones come from  resolved against a theme-derived .  /  cycle focus,  activates the focused button,  activates a clicked button, and  (Esc, and a backdrop click on every modal but the device approval) resolves to the safe  action — each emitting a tagged  on  for the shell to route. The paste gate reuses  and renders the parked  in caret notation so a control sequence in the preview can never drive the terminal (FR-005), returning it verbatim via  for byte-identical delivery.

While a modal exists, [[crates/scribe-client/src/main.rs#TerminalView#ensure_focus]] moves GPUI keyboard focus onto its [[crates/scribe-client/src/dialog.rs#DialogView]] handle. Root dispatch applies the compositor guard, then [[crates/scribe-client/src/main.rs#TerminalView#handle_overlay_key]], before plain Tab may enter [[crates/scribe-client/src/main.rs#TerminalView#focus_next_titlebar_control]]. Tab and Shift+Tab therefore cycle only modal buttons; ordinary titlebar traversal resumes once the modal closes.

The spike wires two representative modals into  — Ctrl+Shift+D opens the close dialog and Ctrl+Shift+K opens the clipboard dialog, the latter a demo with a fabricated preview that is a test seam and so claimed only under `SCRIBE_VISUAL_TEST_SEAMS` — and `tests/e2e/visual/dialogs.sh` requires both modals, their focus transitions, and safe dismissal to change the live window by bounded pixel deltas.

The update confirmation is the first of the five that is a live surface rather than a demo:  routes the resolved  before dropping the overlay, so `DialogOutcome::Update` reaches  and turns into IPC (see ). The other four still only close.

### One modal slot

[[crates/scribe-client/src/main.rs#TerminalView#open_dialog]] keeps what a dialog's answer is owed to ([[crates/scribe-client/src/main.rs#ModalReply]]) with the dialog in the window's one modal slot, so a choice is routed with the reply that dialog was raised for.

A newcomer never displaces a server-held prompt — a LAN device approval, an OSC 52 request or an agent consent. The server is holding a peer, a PTY program or an agent's call open for an answer only the user can give, and the prompt would not come back, so the newcomer is refused; a risky paste that could not show its confirmation is dropped from the gate rather than left parked. Any other open dialog gives way unanswered, which is its safe outcome, and a displaced paste confirmation cancels its parked bytes. Before this the reply lived in separate fields beside the slot: a risky paste from a tab mirror, or a server-dispatched action, replaced the prompt and its reply was silently discarded when the newcomer resolved.

A server withdrawal closes a modal only when the stored reply names it, and a choice delivered by a dialog that is no longer the one in the slot is ignored. The three tests here cover the refused newcomer, a confirmed paste keeping its target session and its exact bytes, ESC included, and a withdrawal leaving other modals alone.

### Prompts end with their connection

When a connection ends, every question the server asked on it ends too, on a local window as on a remote one: an OSC 52 request, an agent consent and a LAN device approval.

The server gave up on them with the connection, and a restarted one counts its request ids from the start again. An answer sent late could therefore approve another program's clipboard request, another agent's call or another device. [[crates/scribe-client/src/main.rs#end_stream]] runs whenever a stream ends, whether or not the watchdog had called the link up, and when the user cancels a retry that had one. It drops what was still parked, then advances [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#prompt_epoch]] and drops the answers still queued. A phone's control request goes with its connection too, on screen and as a queued decision. Every prompt and clipboard read is stamped with the epoch when it leaves its slot. The next tick closes a modal with an old stamp before it raises anything new, and the outbox refuses an answer with one under the same lock as the discard, so a late clipboard read cannot reach the next connection either. A prompt the next connection raised carries the new epoch and is never closed by the old one's end. `a_prompt_is_never_answered_once_its_connection_has_ended` covers all three kinds, chosen and left alone, an answer still queued, and the next connection's prompt; `a_link_lost_before_its_first_probe_reply_takes_its_prompts_with_it` covers a remote link that dies before its first probe reply.

### Close dialog buttons and safe default

Verifies  renders Quit Scribe / Kill Window / Cancel with accent / danger / normal tones, focuses the safe Cancel by default, and shows the active-session-loss warning only when sessions are open.

### Close dialog focus cycling maps to actions

Focus wraps over three local choices or just Disconnect and Cancel on a remote window. Remote actions never resolve to Quit All or Kill Window. Cancel starts focused and dismissal always cancels.

### Update dialog install and restart flows

Verifies the install-available dialog titles "Update Available", defaults focus to the accent Update Now, and keeps live-reload copy, while the restart-required helper cold-restart titles "Restart Required" and offers Continue / Cancel.

### Paste gate reason line distinguishes risk

Verifies  derives the reason line for the multiline-only, control-only, and combined cases, defaults focus to Cancel, and offers Cancel / Paste.

### Paste preview is caret-escaped

Verifies the paste dialog body never contains a raw control byte (ESC renders as `^[`). The dialog only previews the paste: the paste gate keeps the parked bytes it delivers on confirm.

### Clipboard dialog four-button policy

Verifies  renders Deny once / Always deny / Allow once / Always allow with the two Allow variants tinted destructive, focuses the safe Deny once, maps each index to its policy action, and shows the write payload preview.

### Disallowed scheme dialog truncation

Verifies  names the blocked scheme, head-and-tail-truncates a long URI while keeping both ends visible, and defaults focus to Cancel. The view, not the dialog, keeps the full URI it opens on confirm.

A second test runs the window with a recording opener on `PATH` and requires "Open Anyway" to hand it a long blocked URI unchanged.

### Dialog view confirms the focused button

Verifies  followed by  emits the newly focused button's  on .

### Dialog view click and dismissal resolve

Verifies  emits the clicked button's outcome regardless of focus, and that  emits the safe cancel outcome for an Esc or backdrop click.

### Device approval answers are coloured

Verifies the LAN device-approval prompt lowers Decline to the red tone and Approve to the green one, with Decline still the focused default.

### A backdrop click leaves the device approval open

Verifies a click outside the box answers nothing on the LAN device-approval prompt, that Esc still declines it, and that other modals keep dismissing on a backdrop click.

## App State

The master application state lives in the App struct in . It holds all panes, the window layout, IPC sender, input bindings, theme, AI tracker, GPU context, and UI overlay state. The event loop is driven by winit's `ApplicationHandler` trait.

### Render Loop

Each frame collects `CellInstance` arrays from visible panes and UI chrome, uploads them to the GPU instance buffer, and executes a single render pass.

Content dirty tracking avoids rebuilding instances when nothing has changed. A splash screen renders via a separate pipeline during startup.

## Panes

Each terminal session is represented by a  that owns an alacritty_terminal `Term`, VTE processor, grid dimensions, scrollbar state, and cached render instances.

### PTY Output Coalescing

`PtyOutput` IPC messages are buffered per session and drained once in `about_to_wait` by .

Deferring PTY handling until after all input events are processed ensures keystrokes are never blocked behind a queue of output messages. Once drained,  still preserves pane-local synchronized-update frame boundaries before the bytes reach the terminal state, so Codex and other TUIs keep their committed redraw cadence even when multiple IPC chunks were coalesced per session. A `ScreenSnapshot` discards both the session-level byte buffer and any pane-local queued frames for that session since the snapshot replaces VTE state entirely.

### Content Dirty Tracking

The `content_dirty` flag is set on PTY output or resize and cleared after instance rebuild.

Bytes buffered inside a VTE synchronized update (`CSI ? 2026 h/l`) do not mark the pane dirty until the update terminates or its timeout flushes the buffered output.  uses the streaming  so synchronized-update commits stay distinct even when the terminator is split across PTY IPC messages.  then replays one committed burst per redraw while the pane is caught up, but it drains through older queued bursts once backlog crosses the catch-up threshold so stale frames do not pile up indefinitely.  still commits expired sync blocks and marks the pane dirty when an application never sends the closing `CSI ? 2026 l`.

Visible output in the focused pane clears the active selection unless the user is actively dragging, while the shared post-output path still invalidates URL caches and shifts saved selections when scrollback grows.

The cache stores the last-built instances along with cursor blink visibility, terminal cursor hidden state (DECTCEM), focus state, selection range, and display offset. If all match, the cached instances are reused without GPU upload. Tracking the viewport offset prevents scrollback changes from reusing stale cells, while DECTCEM tracking invalidates when a program toggles cursor visibility via `CSI ? 25 h/l` without other content changes.

### Synchronized Updates

Normal live sessions receive the raw synchronized-update markers from the server, and the client decides redraw pacing from pane-local committed-frame queues instead of from raw PTY delivery order alone.

 hands incoming PTY bytes to , which preserves raw `CSI ? 2026 h/l` frame boundaries across message splits before enqueuing the resulting raw frames on the pane.  still lets light traffic present one committed burst per frame, while  switches winit to `ControlFlow::Poll` whenever queued output remains so redraws cannot stall behind a long user-event burst. The pane-local VTE processor still handles the actual synchronized-update buffering, and  mirrors VTE's 150 ms timeout for raw frames buffered ahead of the pane-local processor. Each raw timeout starts when its own block opens, and its BSU-stripped bytes join the queued frames in FIFO order so a timeout cannot overtake an earlier commit or re-enter sync mode.

The client does not reflow blank viewport rows after render because that heuristic could move the live prompt away from the pane bottom.

### Replay Restore

Reattach delivers each session's state as a  — the same zstd-compressed ANSI primitive the server uses for hot-reload handoff.

 decompresses the bytes and  feeds them through the pane's VTE processor, rebuilding the Term durably. The same helper also backs `handle_screen_snapshot` (used by `RequestSnapshot` tooling), so there is one ANSI-feed path regardless of whether the source is a live attach or a per-cell snapshot.

Most panes send their dimensions in `AttachSessions` so the server resizes each session's Term and PTY before building the replay. This eliminates the post-attach resize that would trigger SIGWINCH and corrupt restored content via shell redraw sequences.

 treats Codex sessions as an exception and sends `0x0` dimensions on reconnect. A pre-replay SIGWINCH can make Codex redraw top-anchored before the replay is captured, so preserving the existing viewport restores the prompt at the bottom as expected.

Reconnect restores each pane from its actual pane-tree rect, edge padding, and final workspace tab count before `AttachSessions` is sent. That lets split panes report their real grids up front instead of restoring at full-workspace size and correcting them with a second reconnect-wide resize pass.

Codex panes still keep `last_sent_grid = None` during reconnect, but they only queue a post-restore `Resize` when the incoming replay dimensions differ from the restored pane grid. The same mismatch safeguard covers hot-restart handoff reattach: if the replay dimensions prove the live PTY was not resized yet, the client clears `last_sent_grid`, feeds the replay ANSI at its captured size, restores the local term to `pane.grid`, and lets the normal resize debounce send one corrective `Resize` later. When the replay dimensions differ from the pane grid, Codex panes additionally clear the visible area after the resize to remove content garbled by column reflow — Codex's Ink renderer uses differential updates that may not fully overwrite the stale TUI layout. Scrollback from the replay is preserved. The ANSI encoder preserves soft-wrapped rows by carrying `WRAPLINE` through  and avoiding an extra `CRLF` between rows that already wrap into the next line. `sync_pane_grids_if_stale` enforces that `pane.term` dimensions match `pane.grid` before every render frame as a safety net.

### Padding

There is no content padding. A pane paints its grid edge to edge, and the only
insets the sizing path reserves are ones the paint path actually applies.

The legacy client had an `appearance.content_padding` setting and computed it
per pane from edge adjacency. The GPUI client never inset anything by it, so
the knob only ever showed up as a grid the client reported wider than it
rendered — the setting and its geometry helpers were removed rather than left
as a control that silently did nothing. See
[[client#GPUI Client Spike#Pane Grid Sizing]].

## Layout

The layout system has two levels: the window layout splits into workspaces, and each workspace holds tabs that each contain a pane tree.

### Pane Tree

A binary split tree defined in  where each node is either a `Leaf(PaneId)` or a `Split` with direction, ratio (clamped 0.1-0.9), and two children. Pane IDs are allocated from a global atomic counter.

Splitting a pane automatically re-equalizes all ratios in the tree so every pane rebalances to equal space the moment the split lands. Closing one promotes its sibling into the freed extent; ratios stay unchanged on close.

### Focus Navigation

Directional focus (`FocusLeft`, `FocusRight`, `FocusUp`, `FocusDown`) uses spatial overlap scoring to find the best neighbor.

A pointer press also moves focus: [[crates/scribe-client/src/main.rs#TerminalView#press_focuses_pane]] hit-tests the press against the frame's pane placements and, when it lands in an unfocused pane, routes through the tab-switch path (strip selection, attach, focus report) and consumes the gesture — so clicking into any visible terminal focuses it directly, no tab click required. It runs after the divider hit test so a boundary press stays a resize.

For each candidate pane in the target direction, the overlap between the source pane's perpendicular axis range and the candidate's range is computed. The closest candidate with the best overlap wins.

If no direct pane or workspace neighbor exists in that direction, focus wraps to the opposite edge while keeping the same perpendicular-axis overlap rule. When nothing overlaps on that axis, focus stays put.

### Workspace Layout

Defined in , the window-level tree splits the viewport into workspace regions. Each `WorkspaceSlot` holds a workspace ID, accent color, name, and project root path.

Splitting a workspace automatically re-equalizes all workspace ratios through [[crates/scribe-client/src/workspace_layout.rs#WindowLayout#equalize_all_workspace_ratios]] — which weights each split by the leaf count on either side — so every region rebalances to equal space the moment the split lands. Removing a workspace promotes its sibling into the freed extent and preserves the other ratios. Restoration (`from_tree`) preserves reported ratios and never equalizes.

On reconnect, a reported workspace tree is authoritative for workspace topology. Only the legacy no-tree fallback applies `WorkspaceInfo.split_direction` patches, and each workspace is patched once during startup so later tab or session updates cannot rearrange the live split tree.

`handle_session_list` must apply per-workspace `WorkspaceListEntry` metadata (name, accent color, project root) *after* `reconstruct_workspaces_for_sessions` runs — the reconstruction path does `self.window_layout = WindowLayout::from_tree(tree)` and replaces the layout wholesale, so any names applied before reconstruction are silently dropped. Post-handoff the preserved shells emit no fresh OSC 7, so SessionList is the only source of workspace names at reconnect.

The per-workspace `active_tab_index` reported in each tree leaf is also applied *after* `restore_reconnect_tabs` populates tabs, not as part of `from_tree`. The cold-restart replay keeps the same order: [[crates/scribe-client/src/restore_replay.rs#TabDrafts#add_tab]] shows the tab it just added, so [[crates/scribe-client/src/restore_replay.rs#TabDrafts#set_active_tab]] runs once a region's tabs are all in, to show the one that was shown.

### Tab State

Each tab owns a pane split tree and a focused pane. In the running window those are `PaneShell`'s per-tab `PaneTree` entities and its `focused` map, and the ordered tabs are `TabSessions`.

[[crates/scribe-client/src/restore_replay.rs#TabDraft]] is the cold-restart form of the same data, built only while a snapshot is written or replayed and held beside the layout, not in it. A region's active tab lives on its `WorkspaceTabs` and rides the [[crates/scribe-common/src/protocol/tree.rs#WorkspaceTreeNode]] `Leaf` variant as `active_tab_index`. Client reports it via `ReportWorkspaceTree` on every tab switch () alongside the existing report-on-split/close triggers, so the server's per-window tree (used for handoff and reconnect) always reflects the latest focused tab.

## Tab Bar

GPU-rendered tab bar in  generating  from  using the same glyph atlas as the terminal grid.

 is derived from `ChromeColors` and holds background, active background, text, separator, gradient-top, and accent color values.  carries per-tab title, active flag, optional AI indicator color, and an optional transient `tab_flash` intensity (a short theme-accent blend over the tab background that self-decays over `TAB_FLASH_SECS` ≈0.45s via the same animation/redraw envelope as the scrollbar fade, additive over active/hover styling and the AI indicator). The strip background is the flat window-ground tone (`tab_bar_bg`, no gradient). Every region's shown tab paints its raised card in the pane fill with rounded top corners; the window-focused region's shown tab additionally wears a 2px tick riding the card's top edge inset 8px from each side, in the workspace's effective accent — quiet gray until a project names the workspace — with the bright title, while other regions' shown tabs keep a dim title and hover-only close. Resting tabs draw a boundary mark only against a resting neighbour — a 13px vertically-centred 1px absolute child rather than a left border, so every mark is the same height and layout never shifts by a border pixel; it drops beside the active or hovered tab, whose own fill marks its edges, and at a group's first tab where the pill is the boundary. A tab's close control collapses to zero width while hidden (it stays mounted for focus stability), so a resting tab spends that room on its title. An AI state dot (from `TabData.ai_indicator`) is rendered in the tab when a session has an active AI state. For provider task-label sessions, the title prefers the last hook-emitted task label while that label is active, then falls back to the normal shell title. Tab titles are truncated to fit the available column width. In multi-workspace mode every region displays a pill: named workspaces use the configured-palette label and accent, while missing or empty names use the neutral `workspace` label and muted tab-separator accent. Empty top-row regions carry the existing `GroupBadge` as a standalone pill; lower bars retain it even with zero tabs. `TabData::group_region_x` independently marks each group's first tab, preserving adjacent group boundaries and absolute alignment with the regions below; `TabData::group_accent` still styles region hairlines and active-tab accent ticks. The pill quad and per-cell backgrounds both span `space + name + space + trailing-gap` so the accent fills the full `badge_columns` allocation up to the next tab boundary — the gap cells are emitted with `pill_bg` rather than the chrome bg, otherwise the cell-bg pass would punch through the underlying quad and leave a visible strip between the badge and the first tab.

Tab rows wrap only after subtracting the same rendered badge and right-edge icon reservations used by the text pass.  and active-tab range calculation share that reservation so a narrow workspace cannot allocate a blank extra row while the tabs still fit on one row.

Because tab chrome and tab glyphs are collected into the same `CellInstance` buffer and drawn in one render pass,  must append the tab-bar background before the tab text so the labels are composited on top of their tabs.

When context-window usage reaches the warn threshold (default 70%), a colored `" NN%"` suffix is appended to the tab label.  returns the suffix text and its `srgb_to_linear_rgba` color, or `None` when the threshold is not met or the session is in a pulsing attention state (`PermissionPrompt`, `WaitingForInput`). A `fallback_color` parameter (passed as `tab_text` color by the caller) is used when the hex color string fails to parse, matching the other context displays' invalid-hex fallback behavior. `TabData.context_suffix` carries the result; `tab_display_title` reserves the suffix columns before truncation; `render_tab` emits the suffix chars in the suffix color after the title.

### tab_context_suffix_below_warn_returns_none

Verifies that  returns `None` when context=50 is below the default warn threshold of 70.

### tab_context_suffix_at_warn_returns_warn_color

Verifies that context=70 (exactly at the default warn threshold) returns the warn-band color `#d4a017`.

### tab_context_suffix_at_danger_returns_danger_color

Verifies that context=92 (above the default danger threshold of 90) returns the danger-band color `#c83030`.

### tab_context_suffix_suppressed_when_permission_prompt

Verifies that `tab_context_suffix` returns `None` for context=85 when the session state is `PermissionPrompt`, to avoid competing with the pulse indicator.

### tab_context_suffix_suppressed_when_waiting_for_input

Verifies that `tab_context_suffix` returns `None` for context=85 when the session state is `WaitingForInput`, for the same reason as `PermissionPrompt` suppression.

### tab_context_suffix_present_when_processing

Verifies that a `Processing` session with context=85 returns a suffix in the warn-band color, confirming non-pulsing states show the suffix.

### tab_context_suffix_none_when_no_session

Verifies that an unregistered `SessionId` returns `None` from `tab_context_suffix`.

### tab_context_suffix_none_when_no_context_value

Verifies that a registered session with `context=None` returns `None` from `tab_context_suffix`.

### tab_context_suffix_falls_back_on_invalid_hex

Verifies that when `warn_color` is set to an unparseable hex string, `tab_context_suffix` still returns `Some` and the color equals the provided `fallback_color` rather than `None`, matching the other context displays' invalid-hex fallback behavior.

## Input

Keybindings are parsed from config into a `Bindings` struct in  with over 50 configurable actions.

### Focus Guard

Two layers prevent stray key events from compositor overlays (e.g. GNOME Screenshot) from reaching the PTY.

Both layers also drive : window-focus transitions flow through `notify_focus_change` (a single chokepoint reused by every pane / session focus path) which calls `refresh_ime_allowed`, and the per-tick X11 guard poll re-evaluates the gate so a compositor overlay's reactivation debounce also blocks IME until the window is truly active again.

#### Winit Focus

Keyboard events are only processed when the window has focus (`window_focused == true`). This catches overlays that trigger X11 `FocusOut` events.

#### X11 Active-Window Guard

 polls `_NET_ACTIVE_WINDOW` via a separate `x11rb` connection to detect compositor overlays that skip X11 focus events.

Compositor overlays (e.g. GNOME Shell screenshot) clear or change this EWMH property without sending `FocusOut`. The guard polls in `about_to_wait` and on each key press. A `was_inactive` flag tracks whether the window has been obscured; when `should_suppress_key` or `poll` first sees the window become active again, a `reactivated_at` timestamp is set and keys are suppressed for 300ms from that transition. The debounce is cleared on `Focused(true)` so it only applies to compositor overlay dismissals — not normal focus transitions — preventing the first keystroke from being swallowed when the user alt-tabs or clicks to Scribe.

Off Linux the guard carries an uninhabited field, so [[crates/scribe-client/src/x11_focus.rs#X11FocusGuard]] cannot be constructed at all rather than merely being empty — `from_window_handle` already returns `None` there. That makes the platform-neutral `poll`, `clear_reactivation_debounce`, `should_suppress_key`, and `window_id` discharge `self` by matching a value that cannot exist, instead of silently ignoring it. Keeping `window_id` platform-neutral is also what lets [[crates/scribe-client/src/main.rs#TerminalView#x11_window_id]] stay a single `Option::map` with no `cfg` split: an off-Linux branch that ignored `self` and returned `None` failed the macOS clippy job under `unused_self`.

#### GPUI X11 Handle

Pinned GPUI exposes the X11 XID as `RawWindowHandle::Xcb`, so the rebuild keeps
the guard's direct EWMH comparison without title/PID lookup.

The non-zero `window` field initializes `X11FocusGuard`; the decision and
integration probe are recorded in `specs/016-gpui-client-rebuild/x11-xid-spike.md`.

#### GPUI Terminal Ligatures

Pinned GPUI keeps multi-cell terminal ligatures grid-aligned when its terminal
run is shaped with `shape_line(..., Some(cell_width))`, so the rebuild retains
the `appearance.ligatures` key.

The port batches equal-style cells and uses the forced cell width while
painting. GPUI preserves a zero-advance glyph's offset from its base glyph,
then assigns each advancing glyph to the next grid cell; disabling `calt`
through `FontFeatures::disable_ligatures()` provides the false-setting path.
The demo and source evidence are recorded in
`specs/016-gpui-client-rebuild/ligatures-spike.md`.

### Key Translation Priority

Key events are resolved through a four-level priority chain from layout shortcuts down to raw terminal byte encoding.

On macOS, GPUI application actions reserve bare `cmd+w` and `cmd+q` before that chain and expose them through the native File and Scribe menus. `cmd+w` follows the active window's normal close path, while `cmd+q` defers its terminal-window update until action dispatch returns the active window to GPUI's table, then raises the server-owned close dialog before any process exits; neither chord can fall through to pane bindings or terminal input.

Above the level-4 encoder, the GPUI IME owns composed text through [[crates/scribe-client/src/main.rs#TerminalView#commit_ime_text]], so committed multi-codepoint text bypasses single-key encoding and raw key presses clear stale preedit state only after the press router declines them.

Presses and composed text both ask [[crates/scribe-client/src/key_router.rs#TerminalView#keyboard_owner]] where typed input belongs. Its order is: disconnect dialog, reconnect overlay, a passive window ([[client#GPUI Overlays#Window Manager#Remote-created windows open here]]), displaced window, share prompt, remote picker, command palette, modal dialog, find field, vi mode, terminal. Composed text goes to the palette, picker or find query when one of them owns the keyboard, reaches the PTY only for the terminal, and is dropped for every other owner. A modal dialog is answered before Escape may close a Beads drawer, panel or Flow strip behind it. A composition ends with the owner it started under: a press an owner consumes clears the preedit, and so does the first paint after the owner, or the session it types into, changes.

1. Layout shortcuts (configurable keybindings) produce `LayoutAction` enum values
2. Special commands (command palette, settings, find, hover-preview inline editor)
3. Terminal shortcuts (word navigation, line navigation)
4. Generic terminal key translation produces PTY bytes — legacy xterm modifier encoding, or full Kitty CSI-u when the focused application negotiated the keyboard protocol

Pane-local terminals enable Kitty keyboard tracking so an application's negotiated progressive-enhancement flags shape encoding. [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#new]] turns tracking on; [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#keyboard_mode]] maps all five live Kitty bits plus `APP_CURSOR` (DECCKM) and `APP_KEYPAD` (DECPAM), and [[crates/scribe-client/src/main.rs#TerminalView#focused_terminal_mode]] reads that focused-pane snapshot before every generic press, repeat, or release. The `[terminal] keyboard_protocol_enhanced = false` opt-out clears only Kitty flags; DEC modes stay live so terminfo `smkx` / `rmkx` keeps working. Kitty push/pop state and main/alternate-screen stacks remain owned by Alacritty's per-pane `Term`, so focus and screen switches cannot leak negotiation across panes. The level-4 encoder emits CSI-u for Kitty functional keys whose protocol entries are true codepoints, but arrows, Insert/Delete, Page keys, Home/End, and F1-F12 stay on their Kitty legacy-shaped CSI letter/tilde forms; repeat/release markers are carried in the modifier parameter's event-type subfield. With no Kitty flag negotiated the legacy byte encoding is reproduced byte-identically. Codex panes map Alt+Enter once on its initial press to Codex's newline binding; key releases bypass every press-only router and enter only the generic encoder.

#### DEC Application Modes

The level-4 encoder consults DECCKM and DECPAM so unmodified arrows and numpad keys switch escape forms in app-cursor / app-keypad mode.

Apps such as `less`, `vim`, `top`, and `htop` enable DECCKM via terminfo's `smkx` capability when they start. If the encoder kept emitting CSI form (`\x1b[A`) instead of SS3 form (`\x1bOA`), those pagers silently swallow cursor keys because their terminfo `kcuu1` describes the SS3 byte sequence.

| Key                       | DECCKM off (default) | DECCKM on    |
|---------------------------|----------------------|--------------|
| Bare ArrowUp/Down/Left/Right | `\x1b[A..D`         | `\x1bOA..D`  |
| Bare Home / End           | `\x1b[H`, `\x1b[F`   | `\x1bOH`, `\x1bOF` |
| Modified arrow / Home / End | `\x1b[1;<mod><L>` (same regardless of DECCKM) | same |

 picks the SS3 form when `app_cursor` is set and no modifier is held; otherwise it emits the modifier-aware CSI form. Modified chords always use CSI because SS3 has no slot for the xterm modifier parameter — this matches alacritty's default bindings and xterm's `modifyCursorKeys=2`.

Numeric-keypad keys (`KeyLocation::Numpad`) emit SS3 sequences when DECPAM is active and no modifier is held: digits `0..9` map to `\x1bOp..\x1bOy`, `.,-+*/=` map to `\x1bOn`/`\x1bOl`/`\x1bOm`/`\x1bOk`/`\x1bOj`/`\x1bOo`/`\x1bOX`, and numpad Enter maps to `\x1bOM`.  runs ahead of the legacy / Kitty dispatch so the numpad table wins over the generic encoder for those events.

### Terminal focus keeps Tab for the PTY

Verifies [[crates/scribe-client/src/main.rs#TerminalView#traversal_claims_tab]] never claims plain Tab or Shift+Tab while the terminal root owns focus, and that [[crates/scribe-client/src/main.rs#encode_key_down]] emits `\t` and `ESC [ Z` so tab completion reaches the PTY.

### Chrome focus keeps Tab traversal

Verifies traversal claims plain Tab and Shift+Tab once chrome owns focus, while modified Tab chords and Ctrl+I — a different keystroke that encodes to the same `\t` byte — are never claimed, keeping titlebar tab stops keyboard-reachable.

### GPUI Input Encoder Port

The GPUI rebuild reproduces the level-4 terminal byte encoder in , byte-identical to the winit client's  across legacy xterm, Kitty CSI-u, DECCKM, and DECPAM output.

Because GPUI's `Keystroke` drops numeric-keypad location and a distinct unshifted base vs shifted glyph, the encoder consumes an intermediate [[crates/scribe-client/src/input.rs#KeyInput]] carrying the key token, base character, associated text, modifiers, location, and press/repeat/release state. [[crates/scribe-client/src/input.rs#KeyInput#from_key_down]] and [[crates/scribe-client/src/input.rs#KeyInput#from_key_up]] lower GPUI events into that shape — numpad location is unavailable on this boundary, so callers with richer platform data set it directly. Negotiated Kitty flags and DEC modes travel together through [[crates/scribe-remote-core/src/keyboard.rs#TerminalMode]]. Associated-text encoding drops C0 and C1 controls before building its Kitty field.

The pure byte encoder and key/mode types now live in `scribe-remote-core::keyboard`.
The desktop module retains GPUI event lowering and adapts modifiers at the boundary;
its existing golden fixtures remain unchanged. Mobile input can use the same
legacy, DEC and Kitty encoder without linking GPUI.

The keybinding dispatch above this encoder remains press-only, and the level-4 byte encoder is the binary's own production path: [[crates/scribe-client/src/main.rs#encode_key_down]] and [[crates/scribe-client/src/main.rs#encode_key_up]] call [[crates/scribe-client/src/input.rs#encode]] with the focused pane's current mode. Root key-up handling does not run overlays, bindings, share claims, or the Codex override. A release follows its press instead. [[crates/scribe-client/src/key_router.rs#ForwardedPresses]] remembers the keys whose press was sent to the focused pane's PTY while its application reported releases, and a release is forwarded only when its key is in that set. So the owner at release time does not matter: a key the application saw go down comes up even if a dialog opened meanwhile, and the release of a key that an overlay, a binding, vi mode, the Beads editor or the suspend guard consumed is dropped. The set is keyed by the key's own name, which does not change with the modifiers held. It holds at most 32 keys and is emptied when the window loses the keyboard, when another session takes the focus, and when the application stops reporting releases. GPUI exposes no keycode, and on Linux it names a digit or symbol key by the glyph it produces with the modifiers held at that event: Shift+1 goes down as `!` and, with Shift let go first, comes up as `1`. [[crates/scribe-client/src/key_router.rs#ForwardedPresses#release_for]] pairs those in the one safe case: the released name is owed nothing, exactly one key is owed, and it is the other glyph of the same US-layout key. The release is then encoded with the name that went down. Every other renamed key is treated as never pressed and its release is dropped, which leaves the application with a held key: a shifted symbol released while a second key is held, a glyph a non-US layout puts on Shift, an AltGr level, and a keypad key across a Num Lock change. The port remains verified against `tests/fixtures/gpui-client/keyboard-byte-golden.json`, with production regressions for negotiated Shift+Enter, release routing, Codex Alt+Enter, text-special report-all encoding, C0/C1 filtering, Kitty stack/screen/pane isolation, and live DEC modes.

### GPUI Keybindings Port

The GPUI rebuild ports the keybinding parser and layout-action dispatch from the winit client, retargeted at GPUI's `Keystroke`/`Modifiers` via the intermediate , so no configured shortcut regresses at cutover.

GPUI's backends do not spell shifted symbols uniformly. Linux resolves the keysym at the active modifier level and may drop the shift flag for single-character non-letter keys, so `ctrl+shift+\` arrives as control plus the key `|` with shift clear; macOS can keep the shift flag while still reporting the shifted glyph (`}` for `cmd+shift+]`). Every shifted-symbol default (`split_vertical`, `split_horizontal`, `zoom_in`, `next_tab`, `prev_tab`) was therefore unreachable on at least one live backend until  accepted a binding's US-layout shifted glyph () in both forms. Letters are absent from that table on purpose: the backends already report them by their own lowercase key and keep the shift flag.

 parses every configurable action from  (invalid combos skipped with a warning).  reads the same combo vocabulary as , mapping `cmd`/`super` onto GPUI's platform modifier, and  requires an exact modifier match (ignoring the GPUI function flag) on a key-down event, comparing characters against the unshifted base case-insensitively.  runs the legacy three-level intercept order — layout shortcuts, then command-palette/settings/find, then the seven fixed terminal-shortcut escape sequences — returning a ; the generic byte encoder handles level 4 when it returns `None`. All 50+  variants are enumerated one-for-one against the legacy tables. The module also owns the shell's fixed overlay chords, so that the "a configured binding always wins" rule lives next to the table it outranks — see .

#### One table of bindable actions

Every bindable action is declared once, as a `name => what it fires` row of the `bindable_actions!` table in [[crates/scribe-client/src/keybindings.rs]].

The name is the action's key under `[keybindings]`. From the rows come the `Bindings` struct with one field per action, its parser, which reads the config field of the same name, and the dispatch table: the first row that has a chord fires, so the order of the rows is the dispatch order. A row naming no config field does not compile, and a config field with no row fails the precedence test. Before, an action was a struct field, a parser line and a row in one of five dispatch tables, and a forgotten row left a shortcut that could be configured and never fired.

Two things stay outside the table on purpose. `KeybindingsConfig` in scribe-common is the file format, with its platform-specific defaults; it is pinned by a snapshot test rather than generated. And the settings page has its own order and sections, which are layout ([[settings#Config Application#Keybinding Keys]]).

### Layout Actions

Over 50 variants in the `LayoutAction` enum covering pane, workspace, and tab management, clipboard, scrolling, zoom, and more.

Tab actions: new, Claude Code new/resume, Codex new/resume, close, next, prev, select 1-9. The legacy `new_claude_*` action names remain in config and code and map to Claude Code, while `new_codex_*` opens Codex. Those AI-tab shortcuts send provider/resume intent only through `CreateSession.ai_launch`; `command` remains empty. The server builds the same argv a plain tab gets and appends a shell-specific interactive `-c` command that runs the provider in command position, then exits with its status, so an AI tab's shell, integration, and startup files are identical to every other tab's and the tab ends when the provider does. An interactive AI tab starts at the focused pane's project root when available, falling back to that pane's CWD otherwise: an AI session is scoped to a project rather than to wherever a shell has wandered, so a `cd` deep into a subtree must not move where the assistant is rooted. Also: pane splits, pane focus/cycling, workspace splits/cycling, copy, paste, settings, find, zoom, prompt-jump up/down, and jump-to-failure (scroll to the most recent failed command; when no failed command exists, `signal_no_failed_command` instead fires a non-disruptive scrollbar pulse plus a brief focused-pane tab flash and leaves the viewport unchanged).

[[crates/scribe-client/src/project_tabs.rs#TerminalView#ai_tab_cwd]] resolves the focused session's `ChromeMetadata.cwd` against local roots. Without local grouping the server's region root remains the preferred source. The result travels beside structured intent in `CreateSession.cwd`. Missing focus or OSC 7 metadata and server-forwarded automation without visible focus send `None`, leaving the server's directory check and home fallback authoritative. The resolved value is also captured in the launch binding for later persistence; cold-restart replay bypasses fresh resolution and sends the persisted `LaunchRecord.cwd` unchanged.

A plain new tab and a pane split instead always capture the focused pane's last server-reported CWD, so the new shell continues where the current one is; the split captures it before focus moves to the new pending pane. Both send and persist that directory, and neither consults the project root, which anchors AI tabs only; missing CWD metadata still leaves the server's home fallback authoritative. A workspace split is the deliberate exception: a new region is a fresh context rather than a continuation, so it sends no CWD and always opens at the server's home directory. Smart-selection commands keep their existing semantics: a command opened in a new tab sends no CWD, while a detached coprocess inherits the client process CWD.

### Command Palette

The command palette is a GPU-rendered action picker for common window actions, profile switching, and explicit Claude Code and Codex tab actions, opened from a dedicated keybinding and reusing the normal layout-action handlers.

The [[client#GPUI Overlays|palette]] captures keyboard input before terminal shortcuts. Up/Down and Shift+Tab/Tab navigate, Enter runs the selection, and Escape or clicking outside dismisses it. Its search field shares the find editor’s caret, selection, word movement, clipboard shortcuts and grapheme deletion. Pasted text and input-method commits edit the query locally. An empty result offers Clear search.

### Mouse Handling

Mouse events are processed for text selection, scrollbar interaction, divider drag, tab drag, workspace-pill drag, prompt bar interactions, and context menus.

Selection modes are click-drag for cell, double-click for word or configured Smart Selection, triple-click for line, and quad-click for Smart Selection when configured that way. Scrollbar supports click-to-jump and drag-to-scroll. Divider drag resizes splits with 4px hit tolerance. Tab drag reorders with visual offset.

Once GPUI engages a workspace drag, [[crates/scribe-client/src/main.rs#TerminalView#workspace_drag_shield]] mounts a full-window occluding input surface ahead of the terminal. It claims motion and both release paths, while the root claims Escape, so no drag event or cancel key can become PTY mouse reporting or input. Window deactivation and source disappearance explicitly call `stop_active_drag`; all three tested backends retained an active GPUI drag until that application hook ran.

[[crates/scribe-client/src/workspace_transfer.rs#WorkspaceTransfers]] owns the correlated client half of [[protocol#Client Messages#Workspace transfer]]. Tear arming clears the in-window preview and re-entry restores targeting; arming stays disabled until `Welcome.workspace_transfer` is true. Release mints the target `WindowId` and transfer id but leaves the source layout untouched, and a sole workspace or absent capability sends nothing. Timeout or disconnect retains the same ids and retries after a live capable connection; one matching success parks one target open, every typed refusal becomes status feedback, and late or duplicate results have no side effect.

[[crates/scribe-client/src/main.rs#TerminalView#open_transferred_window]] claims that target with `initial_session: false` and the source window's current size. X11 and macOS use the release cursor as the target top-left; Wayland passes the inherited size while leaving placement to the compositor. Open failure reports committed-but-recoverable state instead of rolling the server transaction back.

#### Moving a workspace into an existing window

A workspace can also land in a window that already exists.

[[crates/scribe-client/src/workspace_transfer.rs#WorkspaceMoves]] owns that correlated half of [[protocol#Client Messages#Workspace move]], and it is deliberately thinner than the tear-out coordinator: a move opens no window, and the server answers a commit with one full `SessionList` per surviving window, so success needs no foreground work at all. Only refusals and requests that never reached the wire produce feedback. `WorkspaceMoveEligibility` is resolved against live state at the moment the frame would go out rather than when the affordance was built, so an absent capability or a destination that has closed since is a pure no-op.

[[crates/scribe-client/src/main.rs#TerminalView#workspace_move_siblings]] is the single source of eligible destinations, used by both the palette and the pointer. It enumerates this process's other GPUI windows, keeps the connected ones whose `Welcome` named a window, and reduces each to the region it currently focuses; a duplicate launch focuses the running client rather than starting a second process, so that enumeration is the user's whole window set and needs no round trip that could go stale. Ordering is by window id, not window-map iteration.

The palette is the platform-neutral path. [[crates/scribe-client/src/command_palette.rs#workspace_move_entries]] offers each eligible window exactly two deterministic rows — one insert at the destination region's right edge, one centre swap — and the swap row carries [[crates/scribe-client/src/workspace_drag.rs#swap_hint_text]] as a dimmed explanatory line, which is the same sentence the pointer's centre zone paints. It is part of the row rather than a hover tooltip because a keyboard-driven palette never produces a hover.

Pointer targeting is X11-only. `TerminalView::cross_window_pointer_supported` gates it: X11 publishes every window's mapped, root-relative frame and keeps delivering drag motion past the source surface, while Wayland exposes neither a global cursor nor client window positions and macOS has no sanctioned native proof for the shipped pill, so both keep the palette as their complete cross-window path. Who owns the pointer is [[crates/scribe-client/src/main.rs#TerminalView#drag_pointer_owner]]'s answer, shared by workspace and tab drags. Inside this window it is this window's, decided from the size GPUI already holds, so an in-window rearrange issues no X11 round trip, unless a sibling overlaps this window (measured once per drag), because a sibling stacked above can cover part of it. Otherwise [[crates/scribe-client/src/monitor.rs#mapped_window_bounds]] turns the window-local pointer into a root position and [[crates/scribe-client/src/monitor.rs#toplevel_at]] asks the X server which top-level is visible there: `TranslateCoordinates` from the root to itself names the root child under the point, walking children top-down and honouring input shapes. Only the sibling whose top-level ([[crates/scribe-client/src/monitor.rs#toplevel_of]], its window manager frame) is that window is probed, so where two Scribe windows overlap the drop goes to the one on top, and a window of another application covering a sibling blocks a drop into it. Before this the first sibling by window id whose rect held the pointer won, which put one of every two overlapping drops into the window underneath. All of this is in logical pixels: the monitor module scales the X server's device pixels by the window's scale factor on the way in and out (`apply_saved_position` takes logical positions too), because a root position built from device pixels plus a logical pointer resolved sibling targets, and placed carried and torn-out windows, twice as far away at scale 2. Tear-outs open at the root origin X11 measures (`root_window_bounds`) rather than GPUI's cached origin, which a reparenting window manager can leave frame-relative. [[crates/scribe-client/src/main.rs#TerminalView#adopt_guest_drop]] then hands that root position to each sibling, which resolves it through the same viewport, divider veto, and [[crates/scribe-client/src/workspace_drag.rs#zone_at]] rule the local drag uses and paints the result with the very same zone element — one preview surface and one `AnimationSettings` for both windows, not a second overlay system. A resolved sibling suppresses tear arming, so the release commits a move instead of detaching.

A centre target explains itself through [[crates/scribe-client/src/workspace_drag.rs#swap_hint]], which returns wording only for `Center` and takes the destination region's usable name or generic wording when it has none. The sentence lives on the zone element itself, and only the fading-*in* live target carries it: an edge transition, cancel, Escape, or blur drops the wording on the frame it happens rather than letting it ride out the highlight's own fade, so no residue survives either path. `tests/e2e/visual/workspace-cross-window.sh` drives both palette rows plus measured X11 edge and centre drops, while `workspace-drag-tearout.sh` retains the same-window preview matrix.

Nothing local moves on release. [[crates/scribe-client/src/main.rs#TerminalView#begin_workspace_move]] sends ids and one operation; a refusal leaves both windows unchanged. [[crates/scribe-client/src/main.rs#ServerTopology#from_session_list]] recognizes a live ownership change when a later list adds sessions or re-files known sessions into different workspaces. [[crates/scribe-client/src/main.rs#park_server_topology]] parks its tree, live session set, and origin before rebuilding the tab strip. Ordinary refreshes and source departures do not overwrite a pending destination layout; the source still collapses through pane retirement.

[[crates/scribe-client/src/main.rs#ServerTopology#should_adopt]] always accepts a parked live ownership change. The reconnect authorship cache cannot veto it: moving out and back can reproduce an older reported tree exactly while the local layout no longer contains that workspace. Ignoring that return left tabs without a rendered region and let a later incomplete report persist the omission. Carrying the origin across the reader/foreground boundary lets [[crates/scribe-client/src/main.rs#TerminalView#adopt_server_topology]] restore the requested edge or swapped slot, active tabs, and pane sessions without mistaking a valid return for an echo. The first list of a connection may retain an authored layout only when all live workspace IDs already have local regions. This also restores a return committed just before its destination lost the stream. Cold-restart replay keeps its own precedence. No IPC schema or capability changes are needed.

When a move empties its source window, the server closes that window after the acknowledged commit. [[crates/scribe-client/src/window_lifecycle.rs#WindowLifecycle#on_window_closed]] accepts a frame naming this window even without a pending close, so an emptied shell cannot remain or create replacement sessions.

Click sequencing is tracked by , which records each press time and position to classify the event as  (Single, Double, Triple, or Quadruple). Multi-click is recognized when a press arrives within 400 ms and 5 px of the previous one. The derived  (Cell, Word, or Line) follows directly from the click kind. `edge_scroll_delta` computes the auto-scroll step for a drag inside the 20 px edge zone at the top or bottom of the content area, but the GPUI client does not call it yet, so a drag selection does not auto-scroll.

OSC 133 `click_events=1` prompt click-to-move is evaluated on mouse release through , only when the press/release left an empty selection. Dragging the live prompt row therefore keeps normal text selection, while a plain click can still send arrow-key movement.

#### Focus follows mouse

Button-free motion into a different painted terminal pane focuses it through the normal session activation path; same-pane, chrome, outside-window, disabled, and pressed motion do nothing.

[[crates/scribe-client/src/main.rs#TerminalView#move_over_grid]] runs the hover
decision after active board, divider, and scrollbar drags, then resolves the
target through [[crates/scribe-client/src/main.rs#TerminalView#pane_at]].
[[crates/scribe-client/src/main.rs#hover_focus_target]] accepts only an enabled,
button-free move onto a session other than the focused one. The target then
goes through [[crates/scribe-client/src/main.rs#TerminalView#activate_session_tab]],
the same path as pointer tab activation.

Inside that path, [[crates/scribe-client/src/main.rs#session_activation]] decides
where the activation lands: a strip that moved takes the full tab switch, an
already-focused session is a no-op, and a session already painted in some pane
— a split sibling under the pointer — takes pane focus through
[[crates/scribe-client/src/pane_shell.rs#PaneShell#focus_pane]] and
[[crates/scribe-client/src/main.rs#TerminalView#focus_pane_session]]. The last
arm is what makes hover focus level-stable in a same-tab split:
[[crates/scribe-client/src/pane_shell.rs#PaneShell#show_tab]] re-showing the
tree it already shows moves no pane focus, so routing a split sibling through
the tab switch left `hovered != focused` true forever and re-fired the focus
log on every motion inside the pane.

The focus move returns before application mouse reporting, selection, link,
scroll, or click handling, so it emits no synthetic pointer input. It changes
only Scribe's internal pane focus and never requests OS window activation.
`terminal.focus_follows_mouse` defaults OFF and is read from the live config;
turning it on enables hover focus without changing ordinary click behavior.

### Drag And Drop

Dropped files and directories are pasted into the focused shell using shell-aware quoting, so GUI drag-and-drop becomes a safe path insertion workflow instead of raw bytes.

 receives `WindowEvent::DroppedFile`, looks up the focused pane's shell basename, quotes the path for POSIX shells, Fish, PowerShell, or Nushell, and sends it through the normal paste pipeline with a trailing space. Shell basenames come from reconnect metadata and `SessionCreated`, so the quoting mode follows the actual session instead of assuming the user's login shell.

### Mouse Reporting

When a terminal application enables mouse mode, button, motion, and scroll events are encoded as xterm escape sequences and forwarded to the PTY.

#### The Wheel Follows The Pointer

[[crates/scribe-client/src/main.rs#TerminalView#attach_wheel]] hangs the wheel off each pane element rather than off the shared grid band, so GPUI's own hit test decides which terminal a scroll belongs to.

The wheel resolves from the pointed-at pane whether or not the window is active. With focus-follows-mouse disabled, this proves wheel routing stays independent of keyboard focus; with it enabled, ordinary pointer travel may already have focused that pane, but the wheel handler itself never changes focus. [[crates/scribe-client/src/main.rs#TerminalView#scroll_pane]] takes the hovered session rather than reading the focused one, and all three wheel consumers are addressed by it: [[crates/scribe-client/src/main.rs#TerminalView#session_mouse_modes]] reads that pane's DEC modes, [[crates/scribe-client/src/main.rs#TerminalView#send_pty_bytes_to]] addresses its PTY, and [[crates/scribe-client/src/main.rs#TerminalView#scroll_session]] moves its viewport and pulses its scrollbar. The focused-pane wrappers ([[crates/scribe-client/src/main.rs#TerminalView#send_pty_bytes]], [[crates/scribe-client/src/main.rs#TerminalView#scroll_terminal]]) remain for scroll chords.

A pane still waiting on `SessionCreated` gets no listener at all — there is nothing to scroll yet.

The jump chip has the same edge-triggered failure mode: its hover predicate
reads the pane's current `display_offset` and painted geometry, so
[[crates/scribe-client/src/main.rs#TerminalView#update_jump_hover]] re-tests
that level from [[crates/scribe-client/src/main.rs#TerminalView#poll_scrollbar_fades]]
against `PointerState::last_position`, not only from
[[crates/scribe-client/src/main.rs#TerminalView#move_over_grid]]. A pointer
parked where the chip will appear therefore gets the hovered paint as soon as a
scroll makes the control visible, without requiring another motion event.

#### Per-Pane Painted Bounds

Every pane records where it painted its grid into its own `GridBounds` sink, keyed by session in `TerminalView::pane_bounds`, so a hit test can never disagree with what paint drew.

[[crates/scribe-client/src/main.rs#TerminalView#prepare_pane_surfaces]] keeps sinks only for sessions in the current pane placements. Hidden tabs therefore lose their last rect before pointer hit-testing can focus or scroll them, while visible split panes keep separate sinks. Scrollbar animation state has a longer lifetime and is retired only when [[crates/scribe-client/src/main.rs#TerminalView#retire_scrollbars]] sees that the session closed. [[crates/scribe-client/src/main.rs#TerminalView#pane_at]] resolves the pointer to a session against the remaining sinks; [[crates/scribe-client/src/main.rs#TerminalView#focused_grid_bounds]] is the focused pane's entry.

That rect is the only thing that places a pane on screen, so [[crates/scribe-client/src/main.rs#TerminalView#publish_pane_sizes]] logs it alongside the native window id from [[crates/scribe-client/src/x11_focus.rs#X11FocusGuard#window_id]]. Neither is recoverable from outside: a client that reopens several windows logs each window's focus guard and each session attach on its own schedule, so log order cannot say which window shows a pane, and the grid rect cannot be derived from the window size and the card insets. The line fires on both the fresh and the restored path, which the pane-adoption line does not, and the rect is the last painted one, so it reads zero until the first frame.

That split is what divides the pointer surface in two. Selection, Ctrl+click links,
and smart selection stay focus-relative because
[[crates/scribe-client/src/main.rs#TerminalView#press_focuses_pane]] runs before
them. The wheel, overlay scrollbar, and jump-to-bottom control resolve their
session by pointer position instead. [[crates/scribe-client/src/main.rs#TerminalView#press_jump_button]] claims its press before focus and mouse reporting. A native
button overlays the painted control for focus, keyboard, and AccessKit Click;
[[crates/scribe-client/src/main.rs#TerminalView#activate_jump_button]] lands on
[[crates/scribe-client/src/main.rs#TerminalView#scroll_session]].

#### The Scrollbar Is A Scroll Gesture

[[crates/scribe-client/src/main.rs#TerminalView#press_scrollbar]] resolves its pane from the pointer and is ordered *ahead* of [[crates/scribe-client/src/main.rs#TerminalView#press_focuses_pane]] in [[crates/scribe-client/src/main.rs#TerminalView#press_grid]].

Dragging a thumb is scrolling, so the press is claimed before click-to-focus and
the held gesture never switches panes. Button-free travel over that pane may
focus it first when focus-follows-mouse is enabled. The distinction keeps
pressed scrollbar motion stable without making the scrollbar a hole in the
hover-focus surface. [[crates/scribe-client/src/main.rs#TerminalView#update_scrollbar_hover]]
sweeps every pane, which also clears the hover on the pane the pointer left.

The hit-test the sweep runs is a LEVEL condition over `metrics.history_size`,
the pane's painted rect, and `scrollbars.panes` membership — all three can
change with the pointer perfectly still, so a sweep driven only by
[[crates/scribe-client/src/main.rs#TerminalView#move_over_grid]] went stale in
both directions: a pane that gained scrollback under a resting pointer never
revealed the bar, and a pointer that left the platform window through the hit
zone left `hover` stuck true, which pinned
[[crates/scribe-client/src/scrollbar.rs#ScrollbarState#tick_fade_at]] at full
opacity and repainted the window on every 16 ms tick forever. The fix re-runs
the same sweep from [[crates/scribe-client/src/main.rs#TerminalView#poll_scrollbar_fades]]
— the idle tick already ticking the fades — against a `PointerState::last_position`
that `move_over_grid` keeps current and a grid-band `on_mouse_exit` listener
clears on `MouseExited`, so the level condition is re-tested on a clock as
well as on motion, with no second timer.

[[crates/scribe-client/src/main.rs#TerminalView#scrollbar_layout]] takes the named pane's own rect. It had always accepted a `session_id` and then measured the focused pane, which was invisible while every caller passed the focused session and wrong the moment one did not.

#### One Gesture Per Left Press

A left press over the grid is claimed by one consumer, and `pointer.drag` records which: a selection, an opened link, the jump control, a pane divider, a workspace divider or a scrollbar thumb.

Pointer motion is routed by that value. [[crates/scribe-client/src/main.rs#TerminalView#end_grid_gesture]] takes it on the left release. It is called from one window-level listener that [[crates/scribe-client/src/main.rs#TerminalView#gesture_end_probe]] registers in paint for the capture phase, with no hover test. The grid band's own `on_mouse_up` fires only while the band is hovered and the event bubbles to it, and `on_mouse_up_out` only while it is not hovered, so a child inside the band that stops the release (the find box, a Beads lane control) used to leave the gesture armed. A selection settles like any other wherever the button comes up, copy-on-select included.

A selection names the session it started in, as a scrollbar drag does. It is extended, settled, copied and abandoned in that pane even after a shortcut has moved the focus, and while it is held no pointer motion is forwarded to an application.

A release can also be lost outright: a compositor grab, a Wayland pointer leave mid-drag, or the window losing the pointer. A window deactivation ends the gesture through [[crates/scribe-client/src/main.rs#TerminalView#abandon_grid_gestures]], and so does pointer motion that reports no button down while a press is recorded. That report is believed only while no other button has come up during the hold: the Wayland backend keeps one pressed-button slot and clears it on any button's release, so after a middle or right click made during a left hold it reports none while left is still down. A selection ended by a lost release is not copied.

Presses forwarded to a mouse-tracking application are tracked beside the gesture, per button and with the session they went to, because a forwarded button can be held while the left button selects. [[crates/scribe-client/src/main.rs#TerminalView#forward_mouse_release]] sends a release only for a button whose press was forwarded, so the release of a focus click, of a chrome gesture or of a Shift-press selection is never reported, and one button's release never ends another's press. The release goes to the session that got the press even after the focus has moved, at the cell under the pointer when that is in its pane and otherwise at the last cell it was told about. That cell is kept with the held buttons and moves only with a report sent to that session, so motion reported to another pane cannot put the release outside its grid. Middle and right buttons go through the same listener, so they are released off the grid too.

A Beads board gesture still ends in `release_board` on the band's own listeners: a board control that stops the release keeps it by design while no card is in flight.

#### GPUI Rebuild Golden Oracle

The future GPUI client ports input byte-for-byte from committed old-client captures before this implementation is deleted.

`tests/fixtures/gpui-client/keyboard-byte-golden.json` captures legacy xterm, Kitty CSI-u, DECCKM, and DECPAM bytes. `mouse-byte-golden.json` captures X10, SGR-1006, and the 1000/1002/1003 motion gate, including `sgr-1006-motion-no-button` at 4,7 and `x10-motion-no-button` at 0,0. The root test-fixture location survives old-client deletion and is copied into the new crate when that scaffold exists; porting beads load the captures rather than recreate expected strings by hand.

The GPUI reporter lives in  and its siblings (, , ), retargeted from winit's `MouseButton`/`ModifiersState` to GPUI's `MouseButton`/`Modifiers` but byte-identical on the wire. The motion gate is the pure ; the click-count / selection-mode classifier and edge-scroll helper port verbatim into  and . A golden byte-capture test replays every `mouse-byte-golden.json` case and the motion-gate truth table against the port.

Encoding lives in ; modifiers go in the Cb field (Shift +4, Alt +8, Ctrl +16) and SGR 1006 vs X10 is chosen per the terminal's `SGR_MOUSE` mode.

Stale mouse modes left behind by a dead foreground program (force-closed SSH, killed TUI) are cleared server-side when the shell prompt returns — the client needs no special handling because the injected DECRST arrives through the normal `PtyOutput` stream; see .

#### Mode Gate

The mouse-mode gate uses `intersects(MOUSE_MODE)`, not `contains`, because `contains` is always false for enabled mouse modes.

`MOUSE_MODE` is a union of three bits (`MOUSE_REPORT_CLICK | MOUSE_MOTION | MOUSE_DRAG`) that alacritty stores mutually exclusively — each DECSET (1000/1002/1003) clears the union then sets exactly one bit, so requiring all three (`contains`) never matches.

 and the wheel-handler mode read both use `intersects`. The other mode reads alongside it (`ALT_SCREEN`, `ALTERNATE_SCROLL`, `SGR_MOUSE`) are single-bit and keep `contains`.

#### Held-Button Tracking And Motion De-Duplication

App-forwarding is tracked separately from native selection so mouse-off behavior is unchanged: `mouse_selecting` still drives native click-drag selection, while `mouse_report_button` records the button currently forwarded to the app.

Drag motion (mode 1002) gates on `mouse_report_button.is_some()`, and the reported Cb carries that exact button rather than a hardcoded Left. Buttonless mode-1003 motion uses xterm's no-button base 3 plus the motion bit, yielding Cb 35 in both SGR and X10.

`mouse_report_button` is set when a press is forwarded.  clears it (and `last_mouse_report_cell`) on **every physical button release** — left, middle, and right — even when the release itself could not be forwarded (mode disabled mid-drag, Shift held), so a button-up always ends a forwarded press.

It is also cleared on **focus and pane transitions** via , the single chokepoint every pane/session/window focus path routes through. A press forwarded to the previously focused pane never sees its matching release, so dropping the tracked button here prevents phantom drag motion being reported to the newly focused pane or after the window regains focus.

The motion gating and per-cell de-dup themselves live in the pure : it reports motion only when mode 1003 (`any_motion`) is set, or mode 1002 (`drag`) is set and a button is held, and only when the pointer has entered a different cell than `last_reported`.  supplies the live mode bits, the held-button flag, and `last_mouse_report_cell` to it.

`last_mouse_report_cell` is intentionally seeded to the press cell when a press is forwarded (see  and the middle/right press arms). This deliberately suppresses the **first** same-cell motion event so the PTY is not flooded while the pointer sits on the press cell — matching alacritty's `cell_changed` semantics. It is not a bug: motion is reported only once the pointer crosses into a new cell.

#### Live-Path Decisions

The GPUI reporter owns the *decisions* around the encoders as pure functions too, so the shell's event handlers hold no policy of their own and the whole gate is unit-testable.

 is the pane's mouse-related DEC private modes, read off the live `Term` once per event by  and then passed by value. Tracking and its motion level are one `Option<MotionReporting>` field rather than two, because a motion level means nothing while the application tracks the mouse not at all; the encoding is a  rather than an `sgr` flag, which also keeps the struct under the workspace's bool-count lint.

 is the one gate every button path asks: an application that enabled tracking owns the pointer unless Shift is held, which is the universal override that lets a user still select text inside vim or tmux.  orders the three wheel consumers — a tracking application first, then the alternate screen's mode-1007 cursor-key fallback (), then this client's own scrollback — matching the winit client's priority exactly.

 converts one GPUI wheel event into signed terminal rows, positive meaning "backwards into the scrollback". GPUI already scales a notched wheel to three rows in its `ScrollDelta::Lines` form (the same factor the winit client multiplied in by hand), so that form passes through and only a trackpad's `ScrollDelta::Pixels` is divided by the row height. The platform sign is "positive `y` reveals the content above", which is traditional terminal behaviour, so `terminal.scroll.natural_scroll` — off by default — is the branch that inverts.

### Resize Coordination

Pane geometry is published from the GPUI layout pass, once per frame, and every whole-pane rebuild carries the geometry it was rendered at so it can be replayed at that shape rather than at whatever size the client has meanwhile moved to.

[[crates/scribe-client/src/main.rs#TerminalView#publish_pane_sizes]] sends `Resize` only for changed measurements. Exclusive windows and the first measurement of a fresh grid reshape locally and ask for a snapshot if dimensions changed. The server processes reports and keys in order, but a deferred reflow may land after a key.

In a share, the measured viewport is an upper bound. During zoom and resize, the client keeps the last authoritative grid and waits for the server to push a replay if the minimum changes. Asking for full scrollback on every step would block input behind snapshots of the old grid. [[crates/scribe-client/src/share.rs#ShareChrome#shared_grid]] tracks this even when one participant remains and the badge is hidden.

#### Attach announces the adopting pane's grid

A tab switch locally places its selected session before attaching, so the attach replay can use the exact grid that session will paint on its first frame.

The focused pane's size describes the outgoing tab, and the two are not interchangeable: a per-tab prompt strip removes rows from only the tab that owns it. [[crates/scribe-client/src/main.rs#TerminalView#switch_tab]] therefore assigns and focuses the selected session locally first, then [[crates/scribe-client/src/main.rs#TerminalView#stream_session]] resolves [[crates/scribe-client/src/main.rs#TerminalView#placed_pane_size]] from that session's measured placement through the same [[crates/scribe-client/src/main.rs#TerminalView#painted_pane_rect]] and [[crates/scribe-client/src/main.rs#TerminalView#grid_size_for]] used by normal publication. It caches that viewport before sending `AttachSessions`. Exclusive panes also reshape immediately. A shared attach replays the current minimum instead, without forcing the switching viewer's viewport on other desktops.

Hidden-but-open tabs also keep their announced size in [[crates/scribe-client/src/pane_geometry.rs#PaneGeometry]]: [[crates/scribe-client/src/main.rs#TerminalView#publish_pane_sizes]] retains every session still in the tab strip and only [[crates/scribe-client/src/main.rs#TerminalView#detach_session]] (close or exit) drops one. That memory is the second source `stream_session` falls back on, so a switch back re-attaches at the grid the session already has — the server-side pre-snapshot resize and the follow-up publish are then both no-ops. This is the terminal-standard rule (tmux resizes a pane only when its size actually changed, commit 5864d71); attaching at the outgoing tab's size instead resized the PTY off its real grid and back on every switch, a SIGWINCH storm plus a doubled replay. On exclusive connections the reader can use the session's display dimensions. In a share, [[crates/scribe-client/src/main.rs#attach_session]] and [[crates/scribe-client/src/main.rs#reattach_visible_sessions]] defer the report to the next measured layout pass. Otherwise a larger desktop could reconnect at the smaller viewer's grid and prevent regrowth when that viewer leaves.

Local adoption performs no wire operation, so the attach still precedes any publish that could send `Resize` or `RequestSnapshot`; the server never sees a resize for an unattached session. The seed `terminal_size` remains only for a brand-new window or cold-restart launch where no measured placement exists yet.

#### Startup announces no speculative grids

A restored window's first frames measure a layout the restore is about to replace, so nothing derived from them may reach a PTY.

On X11 a maximized or fullscreen record opens *windowed* at its restore rect — [[crates/scribe-client/src/main.rs#x11_creation_bounds]] strips the state so GPUI emits no toggle — and the real state is asserted after the map. Publishing during that transient resized every PTY to the pre-maximize rect (a 3×3-section window published 39-column, 5–10-row grids) and requested a full replay of each, then did both again when the state landed: multiple seconds of visible refresh-and-resize churn per start. [[crates/scribe-client/src/main.rs#RestoreRuntime#size_restore_in_flight]] — true while [[crates/scribe-client/src/main.rs#StateRestore]] is queued or asserted, both bounded by the assert landing or [[crates/scribe-client/src/main.rs#STATE_ASSERT_ATTEMPTS]] — now gates three paths: [[crates/scribe-client/src/main.rs#TerminalView#publish_pane_sizes]] returns without announcing (the render loop retries every frame, so the first settled frame publishes once), [[crates/scribe-client/src/main.rs#TerminalView#stream_session]] attaches with a zero `TerminalSize`, and the reader's [[crates/scribe-client/src/main.rs#attach_session]] does the same for any session that has no display grid yet. A zero size is the Codex reattach contract generalized: `attach_flow::send_attach_replay` skips its pre-snapshot resize unless `has_grid()`, so the replay arrives at the session's current — last known, correct — dimensions, and the deferred-grid entry makes the first settled publish announce the real grid. For a typical restart the measured grid equals the one the server already has, so that publish is a server-side no-op with no `RequestSnapshot`: startup costs one replay per pane, tmux's resize-only-on-change rule applied to the whole pipeline.

#### Rebuild Geometry

A rebuild is state, not a delta, so it is only correct at the geometry and scrollback size it was rendered with — carried on [[crates/scribe-client/src/ipc_bridge.rs#InboundEvent]]`::PaneRebuild` and [[crates/scribe-client/src/ipc_bridge.rs#PaneOp]]`::Rebuild` alongside the bytes.

[[crates/scribe-common/src/screen_replay.rs#snapshot_to_ansi]] emits every row as exactly `cols` printable characters — trailing blanks are literal spaces, with no EL or ED to absorb the difference — and ends on an absolute CUP in snapshot coordinates. Fed into a grid one column narrower, every row autowraps, the whole screen scrolls into scrollback, and the viewport is left blank with the cursor parked mid-screen; the shell's own `SIGWINCH` redraw then paints a duplicate prompt onto the wreckage.

[[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#rebuild]] closes that by reshaping the pane grid to the rebuild's own `cols`/`rows` before it hands the bytes to the parser, and no-ops when the dimensions already agree or the wire reported zero. [[crates/scribe-common/src/screen_replay.rs#snapshot_to_ansi]] begins with RIS, which resets both buffers, history, margins, modes, attributes, and cursor before restoring the snapshot; it emits no ED 2, because Alacritty turns even a fresh-grid ED 2 into one synthetic history row. After replay, the drain still normalizes history to the rebuild's authoritative `scrollback_rows` solely for old-server pre-RIS payloads. The reshape is driven by the rebuild rather than by the layout, and only has to hold until the size the client actually asked for comes back as a rebuild of its own — which the `RequestSnapshot` already in flight guarantees. Both producers supply the geometry and history count: the `ScreenSnapshot` path through [[crates/scribe-client/src/main.rs#apply_screen_snapshot]] and the reattach `SessionReplay` path through [[crates/scribe-client/src/main.rs#forward_replay]]. That also covers the bounded-queue overflow resync, which repairs a dropped pane through the same `RequestSnapshot`.

#### Rebuild applies at its own geometry

A 120-column `ScreenSnapshot` rebuild driven through the real [[crates/scribe-client/src/ipc_bridge.rs#PaneOp]]`::Rebuild` path into a pane grid still sized 119x36 leaves the pane at 120x36 with each snapshot row on its own line.

Without the reshape the grid stays 119 wide and the viewport opens on row 18 — half the snapshot has autowrapped into scrollback — which is exactly the blank-pane corruption a window drag produced roughly 25 times a second.

#### Rebuild retains authoritative scrollback

A modern raw replay produces exactly zero or N history rows, while compatibility normalization leaves an old pre-RIS replay at the same authoritative count.

This distinguishes the producer root fix from the N-1 receiver guard and proves genuine scrollback remains usable.

#### Rebuild preserves a scrolled viewport

Before a whole-pane rebuild, the drain commits queued output and captures either the live-bottom state or the viewport's absolute top row.

RIS then replaces the terminal, and the authoritative scrollback trim runs before a scrolled viewport returns through [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#scroll_to_abs]]. An appended replay therefore keeps the same content at the top. When the authority drops old history, the anchor shifts by that dropped prefix and clamps to absolute row zero if its content no longer survives. A live-bottom viewport stays at offset zero. A real ED 3 queued ahead of the rebuild clears the offset before capture and remains authoritative.

### IME Composition

IME is wired via `WindowEvent::Ime` with a per-window `Option<PreeditState>`, gated on focus and surface, suppressing keys only during composition, routing committed text through the existing PTY write path.

The state lives in  (composition text, optional caret byte range, and the absolute scrollback row + column where composition started). The state machine: `Enabled` arms the gate; the first non-empty `Ime::Preedit` creates a `PreeditState` anchored at the focused pane's current cursor cell; subsequent `Ime::Preedit` events update the text and caret on the same anchor; `Ime::Commit` clears `PreeditState` before sending the committed bytes through the normal `ClientMessage::KeyInput` path so the preedit overlay disappears in the same frame the PTY echo arrives; an empty-text `Ime::Preedit` or `Ime::Disabled` cancels and clears the state.

#### Activation Gate

The gate predicate is `window_focused && current_surface == TerminalPane`; the result is ANDed with the X11 active-window guard and pushed to `window.set_ime_allowed(...)` whenever it changes.

 handles the immutable surface check: it returns false when the search overlay, command palette, or close / update / context-menu dialogs are active.  then ANDs that with `!compositor_overlay_active` (the X11 active-window guard, which mutates the post-reactivation debounce) and pushes the result to winit. The pushed value is memoised in `last_ime_allowed` so steady-state ticks (the per-frame `about_to_wait` call on Linux) short-circuit without touching winit IPC; the gate only flips when the computed value differs from the last push. Whenever the gate flips to disallowed, any in-flight `PreeditState` is dropped so focus loss or surface change immediately retires the visual overlay (FR-008) and clears the  short-circuit.

#### Cursor-Rect Strategy

 is re-pushed from the redraw path whenever the focused pane's cursor cell coordinates change or the gate state flips, with a memoized last-pushed rect to dedup redundant winit calls.

The cache lives in `last_ime_cursor_area`, so identical frames skip the winit IPC; pushes are suppressed entirely while the window is occluded (mirroring 's occlusion-gate pattern). `WindowEvent::Resized` and `WindowEvent::ScaleFactorChanged` force an immediate fresh push after the resize handler runs, and focused-pane changes invalidate the cache so the popup re-anchors on the new pane.

#### Preedit Rendering

The overlay layers above the terminal grid and below search / dialog overlays — a theme-foreground underline (Alacritty-minimal) anchored at the composition-start cell on a scrollback-stable absolute row, clipped at the pane right edge.

 computes a `PreeditOverlay { origin_px, cell_px, text, max_cells }` per frame from the saved anchor and the focused pane's current layout, returning `None` while the viewport is scrolled into scrollback (`grid.display_offset() > 0`) so the underline can't render at the wrong visual row. Per-char advances come from `unicode_width::UnicodeWidthChar::width` (matching the renderer's styled-run accumulator), so CJK wide glyphs reserve two cells and zero-width combining marks ride the prior base glyph (a leading combining mark with no base is skipped).  then emits a background fill behind the preedit cells, one glyph per advance via the existing cosmic-text + atlas path, and a 1px theme-foreground underline (hi-DPI scaled to ≥1 physical pixel) — per `research.md#R4`. Because the anchor uses an absolute scrollback row, terminal scroll keeps the preedit pinned to the originating line.

## IPC Client

The IPC connection runs in a background thread with its own Tokio runtime, defined in .

### Communication Flow

The main thread sends `ClientCommand` variants through an mpsc channel to the write task for socket serialization.

The write task serializes commands to `ClientMessage` and writes to the socket. The read task deserializes `ServerMessage` responses and dispatches them as `UiEvent` variants through the winit event loop proxy. `UiEvent::PromptReceived` carries session ID, provider, and prompt text for the prompt bar feature.

Automation requests use that same path in both directions. `scribe-cli action ...` becomes  `DispatchAction`, the server forwards it as  `RunAction`, and the client executes it through the same handlers the keyboard shortcuts and command palette already use.

### Terminal Image Live Scene

Each GPUI pane owns an immutable, bounded CPU image scene that advances atomically beside its text grid.

`TerminalImageLive` records enter the same ordered inbound queue as `PtyOutput`.
[[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#apply_image_live]]
hands each record to
[[crates/scribe-remote-core/src/image_scene.rs#LiveImageScene#apply]], which
clones the committed scene on `Begin`, stages definitions, contiguous bounded
chunks, placements, deletes, and grid effects, then swaps one `Arc` only on a
matching `Commit`. Invalid, stale, interrupted, or incomplete generations drop
their staging state without exposing a partial operation burst.

Definitions and placements retain operation order. Replacement removes the old
image's placements only after replacement bytes complete; delete, screen,
scroll, erase, resize, and reset effects clean active scene state under the
frozen per-session quotas. Classic and Sixel scroll/resize clipping persists as
exclusive logical cell bounds intersected with a conservative placement
envelope, leaving source, destination, and pixel offsets unchanged. Nonzero
offsets extend that envelope by one cell; later scrolls move only placements
whose effective old clip intersects their margin. Resize and Sixel erase also
use the effective envelope. Physical delete selectors use the same clipped
extent, while placeholder cells remain the virtual placement authority and
only an explicit image-id delete removes their placement. Hard deletion derives
definition candidates from placements actually removed; only explicit Image
scope may add an unplaced definition, preventing unrelated data sweeps.
`PaneFrame` captures
the committed CPU scene with the text snapshot but no GPUI image resource or
cache.

[[crates/scribe-remote-core/src/image_scene.rs#filter_terminal_image_placeholders]]
removes `U+10EEEE` and at most its three zero-width coordinate marks from
selection/copy and outbound search queries while retaining ordinary surrounding
and combining text. A typed capability mismatch reaches the visible pane status
strip through
[[crates/scribe-remote-core/src/image_scene.rs#capability_mismatch_message]];
the client continues offering false image capabilities until painting exists.

### Server Lifecycle

Starts and connects to the server process, with a retry loop waiting up to 5 seconds for the socket to appear.

On Linux, the client starts the server via `systemctl --user start scribe-server`. On macOS 13+, the app bundles primary and alternate agents in `Contents/Library/LaunchAgents` and registers them with `SMAppService`; each uses `BundleProgram` and a PATH containing both Homebrew prefixes. First launch registers primary. A stale-server refresh proves the connected PID's active slot, then the serialized registrar verifies that the other slot's lifetime lock is free, asynchronously unregisters that service, and re-registers it from the installed bundle so Apple sees the changed executable. Fixed `--upgrade --launchd-slot=<slot>` arguments let launchd supervise the receiver directly. The serving successor asynchronously unregisters the stopped predecessor, so only the active job bootstraps at the next login; no `kickstart` or detached long-lived server is involved, and legacy per-user plists migrate only while their slot is inactive.

Stable macOS launches also repair bundled AI hooks before any window mode is chosen. Because a DMG install has no `postinst` equivalent, `repair_ai_hooks_on_startup` probes `~/.claude/settings.json` and `~/.codex/{config.toml,hooks.json}` for the current app bundle's `Contents/Resources/ai-hook-{claude,codex}.sh` paths and reruns the bundled setup scripts when they are missing or stale after a first install or app move. That probe is a few substring tests and cannot tell whether a registration is the one this build would write, so the scripts also run once for every installed version: [[crates/scribe-client/src/hook_setup.rs#repair_if_due]] compares a stamp of the app version and resources directory, kept in the state directory as `hook-setup-{claude,codex}.stamp` and written only after a successful run. Each provider is checked independently: a Claude probe, setup or stamp error is logged and Codex repair still runs. An app updated in place therefore gets the new hook table and a re-rendered agent skill at its first launch, as a Linux package does at configure. Dev builds skip the repair, and Claude's `statusLine` is only rewritten when it is absent or still points at an older Scribe bundle, so custom non-Scribe status lines are preserved.

 polls the socket's peer PID after activating the inactive slot and only returns once the connected server differs from the captured old PID. Registration failures leave the old connection in place and surface as refresh/install errors because cold restart cannot repair denied Service Management approval. If a started successor cannot take over within 30 seconds, the client reconnects to the old server and marks `CompletedRestartRequired`; it never kills the predecessor or removes sockets from the automatic path. The serving marker also records the server executable's device/inode identity, so a PID-matched client can detect an installed-bundle replacement even when the path and preserved modification time are unchanged; legacy markers fall back to the later modification/change timestamp during migration.

If the socket is unreachable while a server PID remains alive, the typed autostart failure raises the same restart-required dialog instead of unregistering a job or killing the process. [[crates/scribe-client/src/server_lifecycle.rs#perform_macos_cold_restart]] is reachable only from the detached helper launched after that dialog's primary action. The helper sends `SIGTERM` to every client PID that is still alive, without waiting on the `QuitAll` broadcast, which cannot reach a remote or settings window ([[server#Server#Updater#macOS Hot-Reload#Stopping clients for a relaunch]]). Terminal clients install an async-signal-safe flag handler; every hosted GPUI view observes it on the foreground lifecycle tick, flushes its geometry and restore snapshot independently, and only the last view exits the process. This makes approval work even when IPC is already dead without killing a client before its recovery state is durable. The helper then awaits both unregisters, terminates and verifies all server survivors, clears stale sockets, registers primary, and waits for readiness. Any failure before that verification leaves the sockets intact, and the helper always attempts to relaunch the installed client so a failed recovery does not leave the UI closed.

Manual DMG replacement detection uses the later of the installed server inode's modification and change times. Finder and `ditto` may preserve the release artifact's older modification time, but installing a new inode advances its change time, so the next client launch still activates a warm replacement instead of silently continuing on the old server.

## Desktop Session Control Notices

A desktop client opts into session-specific controller inventories after its window handshake. Input suppression and explicit reclaim apply only to the named sessions, not the whole window.

The same inventory lists every phone or tablet connected to the machine, and
the window always shows it. [[crates/scribe-client/src/share.rs#device_presence]]
turns the list into the status bar's device span: the device's name, or a
count, in the accent colour, and "has control" in the warning colour while a
device holds one of this window's sessions. Hovering lists each device with
what it is doing and in which session, by tab title, and how to take a
controlled session back; a session of another window is named as such.
[[crates/scribe-client/src/share.rs#ShareChrome#tab_device]] marks the tab of
a session a device has open with the remote glyph, quiet while it views or
shares and in the accent while it controls, in the titlebar and the lower
region bars alike, and the tab's accessible name says which. The device list
is copied out of the share state before the tab strip is locked, so the two
locks are never held together.

The shared `IpcSink` blocks keyboard, paste and synthetic bytes for controlled
sessions across every clone. Other panes keep accepting input. `ShareChrome`
uses the existing control hint: the first key explains who holds the focused
session, and a subsequent Enter sends `ReclaimSession`. A cleared inventory
restores input. Reconnect clears stale inventories before accepting fresh state.
`Welcome.session_controls` gates readiness, so old local servers never receive
an unknown opt-in message. A pending mobile request in the inventory raises the
existing modal grant/deny prompt; Enter grants and Escape denies through
`SessionControlDecision`, and an inventory without the request clears it. A
share-participant prompt keeps precedence over a session prompt. Modern inventories include every session's generation.
The sink tags keys and paste with that generation and refuses input while waiting
for fresh state. The server rejects old generations even after control returns to
the desktop, and answers one with the current inventory. Attaching a session that
no phone or other window controls does not change its generation. Old local servers retain the legacy byte path.

## Mobile Session Client

`apps/mobile/` is the Flutter session client for Android and iPhone, backed by `scribe-remote-core`. It offers observation, typing that is shared or taken by lease as the host decides, geometry override and canonical images.

[[apps/mobile/rust/src/api/simple.rs]] is the single generated-binding boundary:
it owns the cancellable dial and session, maps shared errors to a
`FailureCode` enum, deduplicates unchanged frames and control state, projects placements
through the shared geometry module and caches canonical pixels per scene
revision within the 8 MiB budget. `apps/mobile/lib/connection.dart` is the one
owner of the live link: saved hosts, the dial, the session list, frame
polling, control, the ordered input queue and reconnect backoff. Screens
listen to it and never call the bridge. `apps/mobile/lib/main.dart` keeps a
stack of screens in step with it (`hosts_screen.dart`, `windows_screen.dart`,
`terminal_screen.dart`, `board_screen.dart`), so a session that ends or a host
that is left takes its screens with it and the back gesture is the same as the
back button. Screens slide and never fade, so a transition needs no
full-screen offscreen buffer. Leaving a session releases control and detaches on the
same link; only a link that cannot detach is replaced. The look is the
Console design in `specs/031-mobile-session-client/design.md`, with every
colour and type role defined once in `apps/mobile/lib/theme.dart`.
`apps/mobile/lib/terminal_view.dart` paints
row runs, decorations, cursor and three image layers from decoded textures.
A run is consecutive same-colour, same-face printable ASCII, joined across
blanks and laid out once with ligatures, contextual alternates and kerning
off so it matches per-cell painting exactly; other glyphs keep one layout per
cell. Laid-out runs are cached across frames, most recently used last and
capped at 1024, and dropped on leaving a host or opening another session.
Equal backgrounds merge into one rectangle per run. The viewport listens to
the latest frame directly, so a frame that changes only terminal content
repaints the terminal without rebuilding the surrounding controls.
`apps/mobile/lib/storage.dart` round-trips hosts, pins and the device
credential through the phone ([[client#Client#Mobile Session Client#Phone interface]]).

Nothing crosses the bridge as a string the two sides must spell alike. A key
that is not a character is a `TerminalKey`, a character pressed with
modifiers is a chord, and the modifiers are a `Held` of three flags, so the
bit values `apps/mobile/lib/keys.dart` combines them with stay private to
Dart. A failure carries a `FailureCode`, and
[[apps/mobile/rust/src/api/simple.rs#link_lost]] is the one definition of
which codes mean the link is gone and can be redialled. An input failure
carries its delivery uncertainty separately from that code. Every failure
the shared client can report gets
its code and the sentence the user reads in one place
([[apps/mobile/rust/src/api/simple.rs#classify]]), with no catch-all over
the client's errors, its wire errors or the computer's refusals: one added
to `scribe-remote-core` does not compile into the app until it is given
both. A catch-all once turned each new one into a lost link worded for a
developer. A failed socket is worded by
[[apps/mobile/rust/src/api/simple.rs#io_words]] wherever it failed, in the
dial, on a link already up or under the handshake: the system's own text
for it ends in an error number, so a refused, lost or unreachable
connection each gets a sentence. A refusal is worded by
[[apps/mobile/rust/src/api/simple.rs#refusal_sentence]], the one table of
them, which a session's control status reads too; a reason newer than the
app still reads as a refusal. A session that is gone is its own code,
`SessionEnded`, because the link is not: the app returns to that
computer's list on the same link and says the session ended, where it once
closed the link and showed "Disconnected". If that link turns out to be
gone too, leaving the session replaces it. A computer that ends the
connection itself (`ClientError::Shutdown`) is a link that is gone, not a
refusal, and its reason decides what follows. A removed device or remote
access turned off is `AccessDenied`, whether it ends the link or refuses one
request, as is a dial the computer declines:
neither a timer, a return to the foreground nor leaving the session dials
again, because a removed device would raise a new approval prompt. Only the
user's own Reconnect does. Any other reason is a lost link and is redialled.
A computer that is busy, or away from the networks it trusts, has denied
nothing, so returning to the app dials it again. Older computers sent
`AccessRevoked` for every shutdown, which stops the redial too. The reason is
sent just before the close, so
[[crates/scribe-remote-core/src/client.rs#round_trip]] still reads it when the
next request can no longer be written, and the observer repeats it to every
later request. An input waiting behind a read can therefore learn why the
link ended without having attempted a write.

A screen the computer could not capture in time (`NotReady`) leaves the
attachment usable. The app drops unsent input and control, dims the last
screen, and reads again after 0.5, 1, 2, 4 and 8 seconds. If none succeeds it
returns to the list on the same link and says why. A screen read refused for
any other reason (`Refused`), one newer than the app included, returns to the
list the same way at once, with no further read. A denied control request is
also `Refused`, and leaves the session open. When a link cannot detach
and is replaced, the notice of why the session was left goes only on that
replacement, never on a newer link the user made meanwhile.

Anything a read loop or an open meets that
is not a `Failure` is a fault in the app, such as generated bridge code
older than its Rust: the link is given up in sight of the user and not
redialled, and the fault is reported through `FlutterError`, where the loop
once stopped silently under a screen that still looked live. Leaving a
session drops input that has not been sent. The list stays busy until the
old session detaches because the link accepts only one attachment. A late reply
cannot change the new view or send the Enter that would follow a composed
paste. A dial that has its link but not yet its list is made again for the
list. What may be pasted is likewise decided once, by
[[apps/mobile/rust/src/api/simple.rs#paste_problem]]: plain text of at most
4000 bytes. The numbers a frame
does carry (style bits, underline kinds, the default background, the image
placeholder glyph) are named in `apps/mobile/lib/cells.dart`, and a test
holds each to the Rust source it comes from. An agent's state arrives as an
`AgentState`, read from the name the session list carries; a name this app
does not know is no state.

The phone paints a session in its own colours, not the computer's theme: no
theme crosses the wire, so a cell's default text and ground and its sixteen
ANSI colours are fixed in `apps/mobile/rust/src/api/simple.rs` to the
desktop's default theme, which is also what the app's chrome follows. xterm's
own sixteen are not used: its blue is 1.5:1 on that ground, which left
directory names in `ls` unreadable. Colours 16 to 255 are xterm's.

Interface text follows the phone's text size to the largest an iPhone offers.
Boxes that hold text have a least height and not a fixed one: the screen
header, the search field, a workspace entry. From the first accessibility
size up (`largeText` in `apps/mobile/lib/widgets.dart`) a row stops setting
its pieces side by side, where the state would squeeze the name to nothing,
and stacks them: a row's trailing words go under its detail, and a section
label's go beside it only while they fit. A bare glyph stays where it is. In
the session header the state mark gives way before it can push the row off
the screen, and the button under the computers wraps. A sheet menu's rows
span the sheet, so a menu of one short row is not a small box in the middle
of it.

The same app runs on an iPad, which is supported as a larger phone and not
laid out anew. Two things keep that from reading as a mistake: sentences name
the device through `thisDevice` in `apps/mobile/lib/device.dart` ("this
iPad", from the screen's short side, which no phone on its side reaches), and
the list of computers keeps a phone's width in the middle of the screen. The
windows and session screens use the whole width, which is what they are for.

`apps/mobile/lib/terminal_input.dart` is the on-screen keyboard's side of
typing: a hidden text client whose buffer is padding, so that Backspace
always has something to delete, and whose changes become text, Backspace and
Enter for the session. Moving the keyboard's own cursor moves the terminal's.
Android reports that as a selection change in the buffer; an iPhone reports a
drag along its space bar as a floating cursor instead, which becomes one
arrow per ten points of travel and never an up or down. Return differs too.
Android's key has no action and types a line break. An iPhone has no key
without an action (asking for none is an error there), so the app asks for
the one that keeps the Return label, and because an iPhone may then report
one press as both the action and the line break it types, a line break that
follows its action at once is not sent again.

The first screen lists saved computers and, below them, the ones the local
network is advertising. Opening it or pulling to refresh asks the phone
to browse `_scribe._tcp` for three seconds and
lists the hosts that resolved, preferring an IPv4 address. A saved computer
being advertised shows a solid dot; one found for the first time contributes
its advertised name as a display label only. An advert is an untrusted
hint that supplies only an address and port: malformed entries are dropped and
connecting goes through the same fingerprint verification as manual entry.

Every dial, on the local network or over Tailscale, is mutual TLS that verifies
the actual server SPKI before sending a session preamble.
An unknown host requires fingerprint confirmation: the sheet shows the six
words the computer's settings show beside "This device", from the same shared
table, with every hex digit below them. The phone once showed only the hex,
which could not be compared with the words the computer shows. A saved host with a changed key
fails until the user explicitly forgets it. Manual entry reuses a saved endpoint's
pin rather than silently treating it as a new host. Storage failure never
falls back to plaintext or silently removes a remembered pin.

A computer already trusted at one address is recognised by its key at another
(`SavedState.knows` in `apps/mobile/lib/storage.dart`): a phone paired at home
reaches the same computer over Tailscale without being asked again, since
only the holder of that key can present it. The computer admits the phone the
same way, by the one approval it gave.

A host saved as reached over Tailscale differs in three small ways and no
others: its default port is the Tailscale listener's, the phone is asked
whether a VPN is up before dialing so that "Turn on Tailscale" is what the
user reads, and of the addresses its name resolves to the Tailscale one is
dialed. That path was plaintext until 2026-12-19, with the computer admitting
phones of its own Tailscale account, a rule no phone can meet on a tagged
computer ([[server#Remote Control]]).

A computer's refusal is shown as a sentence
([[crates/scribe-remote-core/src/client.rs#refusal_words]]); the phone once
showed the single word the computer sends.
Backgrounding cancels an in-flight dial and closes the observer. Foreground
reconnect uses bounded backoff and returns only to viewing, never window takeover.
The wait before a redial is a timer of its own and not the one that paces
screen reads: the last screen stays up and still scrolls while it runs, and
scrolling re-reads the screen, which once called the redial off.
One frame request is outstanding at a time, and unchanged Rust frames and control
state do not cross the UI boundary or trigger a repaint. Control operations ignore
older viewport callbacks and force the next frame across the cache boundary.
The phone reads the session list every two seconds while connected and again
on return from a terminal. `Needs you` shows waits, approvals and errors.
The host acknowledges a waiting prompt on typing, even before Enter
([[server#Mobile Session Observation]]). Errors remain until the agent updates them.
On a host that announces it, the same refresh reads the window layout
and the screens some picker is showing, and both cross the bridge only when
they changed. The windows screen lists each window's workspaces as entries
that wrap onto as many lines as they need, each with its colour, name, tab
count and most urgent agent state, and draws only the chosen workspace
beneath them, so a window of many workspaces stays one screen wide.
`apps/mobile/lib/window_map.dart` draws that workspace the way the desktop
does, in the desktop's two chrome tones: a bar of tabs sharing the width over
the pane cards of the tab that is showing, whose card is outlined on its top
and sides and painted one pixel over the pane's top edge so the two read as
one surface. Each pane is painted from its session's current screen, as real
characters where a cell is at least 2.2 dp wide and otherwise as one bar per
run of text in its own colour. An entry chooses the workspace a window shows
and a tab the tab a workspace shows, both kept in the connection and never
sent to the host; a pane opens its session. Previews are asked for only the
panes showing, one tab of one workspace per window. Typing in the search
field replaces the windows with a flat list of matching sessions, which is
also what a host too old to describe its windows gets. Previews stop while a
session is open. By default a drag pans a wide screen or walks back one row
at a time through the screen and then host history. Pinch and fit-width change
only the local text size. A phone allowed to type can explicitly choose
`Scroll inside the app` when the host advertises wheel input (see
[[protocol#Mobile Display Frames]]). Vertical drags then send wheel notches at
the touched cell, accounting for pan and text size. Flings send nothing and
only one notch may be in flight. Losing input permission or leaving the
application's mouse mode turns forwarding off. The choice is in the session
menu, which then offers `Scroll on this phone only` to pan locally again; it
is how a fullscreen application such as Pi shows its earlier messages, and it
scrolls them on the computer too. Copy is user-initiated; terminal content is not
stored on disk. Android screen capture is disabled. iOS execution is deferred.

Take/release controls apply to the selected session. Under request-and-grant
the same control shows the request as pending and offers cancellation; a denial
or lapse is shown once. Taking control raises the keyboard and typing goes
straight to the session with no draft field. On a host that shares, the
status's `shared` flag replaces all of that: `Connection.canType` is true from
the first frame, the key row stands where the control bar would, the header
says "Shared", and the session menu offers neither release nor resize. Every
typing path asks `canType`; only resize and release ask for the lease. Typing
that stops because the host stopped sharing or took control back clears the
queue and says which; a lease that turns into sharing is not a loss.
`apps/mobile/lib/terminal_input.dart` opens the keyboard as a password-style
field, which keyboards neither predict, correct nor learn from, over a hidden
padded buffer, and forwards only the difference from the last committed
buffer: characters as text, deletions as Backspace, a line break or the
keyboard's action as Enter, and a move of the keyboard's own cursor as arrow
keys. Text still being composed stays local and is shown above the key row
until committed. The key row supplies Esc, Tab, arrows that repeat while held
and latching Ctrl and Alt: one tap arms a modifier for the next stroke from
any source, a second locks it and a third clears it. A sheet of further keys
stays open, undimmed, while its keys are tapped, and leads to Compose, a
multi-line field with autocorrect and dictation whose text leaves the phone
only on Insert or Send; text with line breaks is sent as a paste. Hardware
keys type straight into the controlled session unless a sheet is on top;
`apps/mobile/lib/keys.dart` lowers each press to a named key, a Ctrl/Alt chord
or literal text. The right Alt key is AltGr, and Option on an iPhone keyboard:
it types the character the layout puts on that key, such as `@` on a German
keyboard, and is a plain Alt where the layout has none. Android returns no
character for an Alt combination its layout does not define, which is what
tells the two apart. The left Alt is always Alt. Strokes leave through one ordered queue that joins
consecutive typed characters into one write, lets a held key repeat only as
fast as the link delivers, and drops everything queued after a failed send or
lost control. An acknowledged stroke triggers a frame read at once instead of
waiting out the 50 ms poll timer. Paste reads the clipboard only on that tap,
previews the text with a line-break warning, and sends one `Paste` after
confirmation, behind any strokes still queued. An iPhone skips the preview
for one line (`confirmsPaste` in `apps/mobile/lib/terminal_screen.dart`): iOS has
already asked whether to allow the paste, a second question only repeated
it, and one line runs nothing until Enter. Text with a line break is still
previewed there. Apple's own paste button would drop the iOS question
instead and was not built, because it needs a Mac to build and check. Queued strokes and latched
modifiers clear on control loss, session change and backgrounding, and the
keyboard closes with the control that let it type. Leaving a session still
tracks the reply to any input already dispatched to the bridge.
[[crates/scribe-remote-core/src/client.rs#Observer#input]] tracks whether a
write might have reached the session, even when interrupted. A close warns
provisionally for unfinished requests; an acknowledgment or definite refusal
clears only that request's provisional warning. Composed text is the exception:
acknowledged after its link closed, it has already been reported unsent and is
still in the sheet, so its warning stays. An answer that reached the bridge
before the close is returned and not replaced by the close. Warnings count sessions by
ID and show their titles, including sessions the user has left. An uncertain
write is never sent again, but observation redials a lost link regardless of
which request detected it. The warning survives reconnect until the user
marks it checked.
A keyboard-shortened view follows the cursor rather than changing PTY geometry. Only
the explicit resize action in the session menu, available while controlling,
resizes the host session, to the cells the phone shows at the current text
size with the keyboard away, and says so before it does.

Graphics-capable reads carry the host's committed scene. The Rust bridge pulls
canonical pixels once per image and scene revision in bounded chunks, retains
at most 8 MiB, and sends the UI only the images it reports missing for that
revision. If the host's definitions change during a pull, the frame is
delivered without the images still missing and read again, so text never waits
on pixels. Flutter decodes RGBA into textures that live as long as the
revision, swaps them in only once the replacements are ready, and paints
classic Kitty/Sixel placements through the shared geometry rules in three layers
around cell backgrounds and text. Unicode-placeholder images decode their cells
from the frame's retained combining marks and colours, one clipped paint per
cell. Over-budget scenes are labeled rather than painted partially.

Status, error and delivery-warning text are live regions, so TalkBack announces
control changes without reading terminal cells; row keys carry spoken names,
the latched modifiers report a toggled state, and every state is a dot plus a
word so colour is never the only signal. `apps/mobile/lib/notices.dart`
registers the bundled font license and `assets/rust-licenses.txt` with
Flutter's license registry, and the first screen's menu opens the standard license
page. `apps/mobile/generate-notices.py` rebuilds that asset from the license
files of every crate the bridge links, grouped by identical text; rerun it
after `rust/Cargo.lock` changes.

### Project bar and board

A session inside a project shows one line under its header for what the desktop shows around the same terminal: the state of its CI runs and what its Beads board holds. Each half opens the rest, and nothing here changes a run or an issue.

`apps/mobile/lib/connection.dart` keeps `Connection.project` current while a
session is open, on a host that announced it
([[protocol#Mobile Display Frames]]), and
`apps/mobile/lib/project_bar.dart` draws the line from it. A project is its
workspace's, so it is asked for by the workspace a session is in and kept
when another session of the same workspace is opened. A project with
neither runs nor a board takes no room at all. The runs half speaks for one
push when several are showing: one known to be active, else one that was
active at its last check, else one that failed, else the newest (`leadHead`).
It shows a dot and a word with the branch and a count of the others. A fresh
running push breathes in the colour of work in flight, a queued one is a ring,
and a push the computer could not refresh says "Stale" in place of a state
that may no longer hold. The board half names what is open on it: in progress,
ready and blocked when it has the line to itself, and only the first of those
when it shares the line. The halves share the line while each has room for its
words and go one above the other on a narrow phone or at large text. Each is
a single run of text cut short as a whole, so nothing overflows, and its
spoken label says all of it.

The bar shows whenever the header does, the keyboard up or not. It costs 44
dp of terminal, and hiding it under the keyboard would have made the cells
the session menu offers to resize to disagree with what the phone shows
once the keyboard is away.

The runs half opens a sheet of every push with each of its workflows. Queued
workflows say "not started" regardless of timestamps. A fresh running
workflow's elapsed time advances each second; a stale running workflow no
longer pulses and shows its elapsed time at the last observation. Finished
workflows show their duration. Missing times and unknown states say why no
duration is shown. Tapping a workflow copies the link to its run. The link is
built on the Rust side ([[apps/mobile/rust/src/api/simple.rs#run_link]]) and
only for a repository GitHub could have named, since the name comes from the
computer and ends up in a link. It is copied, not opened: that needs no new
dependency, and the phone's own GitHub app or browser takes it from there.

The board half opens the app's fourth screen, `apps/mobile/lib/board_screen.dart`,
which is in the stack `main.dart` keeps in step with the connection
(`Connection.boardOpen`), so the session that ends takes its board with it.
The keyboard closes as it opens, because the keyboard types into the
session. A desktop lays five lanes side by side, which a phone has no width
for, so the lanes are entries that wrap as a window's workspaces do, each
with its count, and one lane's issues are rows beneath them: a title on up
to two lines, then id, priority and age, and how many issues block it. The
board opens on work under way, else on what could be started
(`openingLane`). A lane that holds more than the 200 it carries says how many
are showing.

An issue opens to a sheet made only from what the board already carries:
the title a row cuts short, its lane, its epic, and each issue it waits on,
by title and lane where that issue is on the board and by id alone where it
is not. Its id can be copied, to use in the session. There is no issue
detail and no editing: a phone is a remote viewer, and the computer answers
those to the local owner of a window only
([[server#Mobile Session Observation]]).

The app holds the revision of what it shows and names it when it asks, so
every five seconds it sends a few bytes and is sent a few back until
something changed; `apps/mobile/rust/src/api/simple.rs` passes both through
and keeps no copy of its own. Asking what the project shows costs the
computer nothing but that read. Asking for the board's issues is what has
the computer read the board again, so `Connection._boardDue` does it no
more than looking warrants: when a session is opened, which also means the
board opens with its issues already there and that a board the computer
could not read before is tried again, once a minute while the workspace has
a board, which is how often a desktop's pinned board
reads, and every round while the board is on screen. It also asks at once
when the totals name a board that is not the one held.

A run's times are the computer's.
[[apps/mobile/rust/src/api/simple.rs#project_view]] moves them onto the
phone's clock by how far the two differ, which the reply says, so a run's
elapsed time is right however wrong either clock is.

The bar has a board half only for a board the computer has read, as a
desktop shows its mark only then. One whose later read failed stays on
screen under a line saying why, and so does one whose computer went away. A
session reopened after a dropped link keeps what its workspace's project
showed, and the board if that was on screen, and is sent nothing new unless
something changed while it was away.

A finished run does not stay on the bar: the computer shows one that passed
for ten minutes and one that failed for a day
([[server#Server#Sessions#GitHub Actions Tracking#Shown heads]]), and takes a dismissed one
off the phone as it does off its windows.

### Demo computer

The first screen always offers a demo computer: sample sessions that run inside the app, so every screen can be tried with no computer to hand. It needs no network, pairing, approval or storage.

It exists for two readers. Someone who installs the app before setting up
their computer would otherwise see an empty list, and whoever reviews the
app for a store has a phone and nothing else. A list of screenshots would
serve neither, so the demo is a real host and not a mock of the screens.

`apps/mobile/rust/src/demo.rs` is that host. It answers the session protocol
([[protocol#Mobile Display Frames]]) to the app's own client over an
in-memory pipe, which [[crates/scribe-remote-core/src/client.rs#Observer#over]]
accepts in place of a verified TLS stream, so the Rust client, the bridge,
`Connection` and every screen run unchanged: the window map with its
workspaces, tabs and previews, attaching, taking and releasing control,
typing, the key row, paste, scrollback, resizing a session to the phone, and
the project bar with its runs and board
([[client#Client#Mobile Session Client#Project bar and board]]).
`apps/mobile/rust/src/demo/project.rs` makes those up: a push whose tests
pass a minute and a half after the app opens and whose package builds for a
minute more, so the bar has something to report, and a board of eight issues
with one in every lane. The sessions of the first workspace are in that
project; the notes session is outside it and shows no bar.
[[apps/mobile/rust/src/demo.rs#Host#answer]] is the whole server: one
request, one reply. Images are the one thing a session can show that the
demo does not.

Its four sessions are scripts in `apps/mobile/rust/src/demo/programs.rs`,
and nothing is executed on the phone: there is no shell behind them, which
an iPhone would not allow anyway. One is a shell with a dozen commands over
a made-up home directory, with history, completion and the usual control
keys. One is an agent that waits for permission, works when given it and
then idles, so the list has a session waiting on a person and the state
marks move. One is a server printing a log line every second and a half,
which gives scrollback something to scroll. The last has already printed how
to connect a real computer. Their words say what they are: the shell opens
by saying it runs inside the app and that nothing leaves the phone. Nothing
they print is wider than 46 columns, which is what a phone shows of an
80-column session at its usual text size, so the demo reads without panning.

A session keeps its lines unwrapped and lays them out for whatever grid is
asked ([[apps/mobile/rust/src/demo/screen.rs#Screen#frame]]), which is what
lets it reflow when the phone fits it to itself and back to 80 by 24 on
release. Text is laid out by display width, so whatever a keyboard can send
(wide characters, combining marks) still makes a frame the client accepts.

The computer is one per process and outlives a connection, as a real one
does: the app drops its link in the background, and returning finds the
sessions as they were. A connection that ends gives back any control it
held. On the Dart side the demo is one constant, `demoHost` in
`apps/mobile/lib/connection.dart`, known by identity: connecting to it skips
the VPN check, the device credential and the dial, and it is never saved,
so it cannot appear among the user's computers or be mistaken for one.

### Phone interface

What the app asks of the phone it runs on is declared once, in `apps/mobile/pigeons/device.dart`, and generated into the Dart caller and the Kotlin and Swift interfaces the two phones implement.

A side that drifts from the declaration stops compiling, and CI fails when
the committed output is not what the declaration generates. The questions
are few: load and save the state (opaque bytes, at most 64 KiB), search the
local network, whether a VPN is up, the app's version, what the phone is
called, and on Android install an update. `apps/mobile/lib/device.dart` holds the two callers, which
tests replace.

Policy lives in Dart so that it is written once. The service name, the
search window and the result limit are passed down with each search. A phone
answers a failure with a code alone, declared beside the questions, and
`deviceProblem` words it; Android and iPhone therefore cannot say one failure
two ways. Only Android's install failures still carry their own text, since
no second platform repeats them.

How each phone answers is deliberately its own:

- **Saved state.** Android seals it with a Keystore AES-GCM key in a
  no-backup file. An iPhone keeps it as one Keychain item, readable only
  while this device is unlocked and never synced or restored elsewhere,
  which needs no file or cipher. Keychain items outlive an app's removal, so
  a marker file that is deleted with the app lets the next install forget
  the earlier identity, as Android does; the item is deleted only once the
  marker is written, so a failure to write it cannot cost the identity on
  every launch.
- **Search.** Android uses `NsdManager`. An iPhone uses `NWBrowser`, may
  browse only for services its `Info.plist` declares, and resolves each
  result with a UDP connection, which yields an address without sending the
  computer anything. Its window opens when the browser is ready, and a
  refusal by the user is its own code, so the app can say to allow the local
  network. Raw mDNS from Rust was rejected: on iOS it needs an entitlement
  Apple must grant.
- **VPN.** Android asks whether the active network is a VPN. iOS always has
  tunnel interfaces of its own, so an iPhone looks for one holding a tailnet
  address: 100.64.0.0/10, or fd7a:115c:a1e0::/48, which is all a device has in
  a tailnet with IPv4 turned off.
- **Name.** Android answers with the name its owner gave the phone, or its
  model where it keeps none. From iOS 16 an iPhone tells an app only its
  kind, "iPhone" or "iPad", unless Apple grants an entitlement, so two
  iPhones announce the same name. The app sends the answer with every
  connection; [[crates/scribe-remote-core/src/client.rs#announced]] trims it,
  cuts it to 64 characters and falls back to "Scribe mobile" when nothing is
  left. The computer shows it on the approval prompt and beside what the
  phone has open, and never trusts it: identity is the phone's certificate.
- **Screen privacy.** Android refuses capture outright. iOS cannot refuse a
  screenshot; `PrivacyCover.swift` covers the app once it is in the
  background, which is in time for the app switcher's picture, and while
  the screen is recorded or mirrored. From iOS 17 it follows the scene's
  capture state, before that the screen's.

An iPhone has no installer: the App Store updates it, so the updater is
enabled only for a released Android build and an iPhone build shows its
version where an unreleased Android build says it is one.

### Self-update

A released build of the app finds a newer release by itself and installs it on one tap. Android, not the app, decides the file is genuine: it replaces an app only with one the same key signed.

`apps/mobile/lib/update.dart`'s `Updater` asks the platform for the app's own
version code at launch and reads `scribe-mobile.json` from the stable
latest-release address ([[architecture#Build Tooling#Mobile Release]]). A
higher code than its own is an update, which the first screen offers above the
computers; nothing is downloaded until the offer is tapped. The check at
launch is silent unless it finds one, and the same check from the menu says
what it found. A phone keeps an app alive for days, so launch alone would
leave a release unnoticed that long: the updater also watches the app's
lifecycle and reads the manifest again when the user returns to it, once the
last reading is a day old. A check that failed left no reading, so the next
return tries again, and these checks never disturb a notice already showing.

The APK is fetched from the release the manifest redirect named, not from the
stable address again, so a release published between the two requests cannot
pair one release's manifest with another's file. The download must be exactly
the size the manifest gave before `MainActivity.installUpdate` sees it. That
reads the file's package name and version code back and refuses anything that
is not a newer build of this app, then streams it into a `PackageInstaller`
session restricted to this package and commits it. Android answers through a
`PendingIntent` to `UpdateReceiver`, a receiver rather than the activity
because Android will not start an activity for an app that is in the
background or already replaced: it either shows its own confirmation, which
includes letting the user allow installs from this app the first time, or
installs at once where it permits an app to update itself unprompted (Android
12 and later). A successful install ends the process, so the notice says the
app will close and the user opens it again.

Only the release script passes `SCRIBE_UPDATES`, so a development build,
signed with a key no release could replace, never looks and says it is one
where a release shows its version. A build for a store that forbids
self-updating would leave that define out and drop the two install
permissions from the manifest.

## Remote Control

The desktop client attaches to a remote window over Tailscale or LAN, shows its host and connection state, and lets the user disconnect independently of the owning machine.

The owning side is  and the wire contract is . The picker starts a separate desktop client. Its dial target determines the connection, even before approval or after a link failure. `SCRIBE_REMOTE_NAME` carries only the display name, falling back to the dial address. The native title names the host. The [[client#GPUI Titlebar]] frame follows the dial target through approval, displacement, reconnection and theme changes. A local window stays local when a shell reports an SSH hop or another device takes control. Remote launches ignore `SCRIBE_JOIN_WINDOW` and skip local restore claims, local snapshot persistence and automatic reopening of sibling windows. The owning machine's own status indicators are separate — see .

Feature 014 adds a direct-LAN connecting path (`SCRIBE_LAN_DIAL`, mutual TLS + device approval) beside the tailnet dial — see  — plus the owning-side approval prompt this machine raises for an unknown LAN device — see . The picker merges both peer sources () and the status bar shows which transport a controlled window uses ().

Feature 015 turns the connecting side into a live participant in a shared window rather than a sole controller: a shared client keeps receiving live output but, as a viewer, suppresses its own input and offers a take-control affordance, tracks the roster, and shows a status-bar presence badge. The frozen  banner now appears only for `SingleController` displacement, never for a shared join. The default picker attach also becomes a non-takeover additive join. See .

### Remote Dial

When `SCRIBE_REMOTE_DIAL` is set, the client dials the peer's `host:port` instead of the local Unix socket, over mutual TLS with the `LanHello` preamble before any `Hello` ([[client#GPUI Remote Tailnet Surface#Connecting side: the tailnet dial]]).

[[crates/scribe-client/src/main.rs#supervise_connection]] races the entire remote supervisor, including waits between attempts, against the user's disconnect request. Neither route starts or upgrades the peer's server or falls back to a local terminal.

### Reconnect State Machine

After an established remote desktop loses its link, [[crates/scribe-client/src/remote_connection.rs#supervise]] retries the same host and the window assigned by `Welcome`. Only explicit reclaim can request takeover on a redial.

A transient failure or busy host gets up to eight retries, starting at 500 ms and doubling to a 15 s cap. An initial failure, changed device identity, definitive refusal or policy sever stops automatic attempts. [[crates/scribe-client/src/remote.rs#ReconnectOverlay]] names the peer and attempt. Escape cancels the delay or in-flight dial. Once disconnected, Enter retries and Escape closes this client window. Key repeat and backdrop clicks cannot dismiss a recovery prompt.

[[crates/scribe-client/src/ipc_bridge.rs#IpcSink#reset_remote_outbox]] drops old commands and input at disconnection and before rejoining. An interrupted create may already have run. The new `SessionList` supplies the truth instead of replaying a command, and settles the creates that were lost ([[client#GPUI Client Spike#Session Lifecycle#Creates lost with their connection]]). [[crates/scribe-client/src/main.rs#reattach_visible_sessions]] restores surviving subscriptions and requests fresh viewport measurements. An occupied window stays behind its reclaim banner. If the host still counts the old stream when the replacement arrives, [[crates/scribe-client/src/remote_connection.rs#Occupancy#released]] watches subsequent window lists for a release or a drop in the participant count. The client then retries a plain claim. A matching device name never grants takeover.

Each connection reports how it ended as a [[crates/scribe-client/src/remote_connection.rs#LinkEnd]]: this window's acknowledged close, a policy sever with its reason, the last terminal exiting while offline, or a released window. A stream that failed is the error beside it. [[crates/scribe-client/src/remote_connection.rs#next_step]] maps that ending, a pending reclaim, whether the window was ever usable and the attempt number to one of four steps: stop, reclaim, retry or a settled prompt. A released window is rejoined on the ordinary retry budget and backoff even if this window was not yet usable, because the host has just admitted this device and reported the window free. Before 2026-12-23 the release travelled as an error string, so a manual retry that met it settled on "Can't reach" for a free window and needed a second Enter.

A failed first launch and a last terminal exiting while disconnected are different cases. If no terminal was acknowledged and the new inventory is still empty, the initial shell can start. If previously attached sessions are all gone, the window exits as it would after a live last-session exit. A retired stream loses its clipboard jobs, consent prompts and capability state. The next stream must receive `Welcome` before dispatching application work.

[[crates/scribe-client/src/remote_connection.rs#RemoteGate]] holds those admission rules for a remote host's frames. [[crates/scribe-client/src/remote_connection.rs#RemoteGate#admit]] only rules on a frame ([[crates/scribe-client/src/remote_connection.rs#Admit]]): dispatch it, dispatch it and arm the first shell, drop it, acknowledge a probe reply with or without waiting for the drain, raise the lost-control banner, end the connection, or reject the stream. [[crates/scribe-client/src/main.rs#admit_remote]] carries the ruling out, so the rules are tested as a table without a stream. The local socket has no gate.

[[crates/scribe-client/src/remote_connection.rs#LinkWatch]] gives the initial inventory a fixed 20 seconds. It then queues `ListWindows` behind the attach requests. The reply shares the replay stream. [[crates/scribe-client/src/remote_connection.rs#ProgressReader]] records incoming bytes, including partial frames. Each probe has both a silence budget and a total limit. Traffic can extend the wait, but cannot substitute for `WindowList`.

| Probe | Silence budget | Total limit |
| --- | ---: | ---: |
| Initial attach or reconnect | 60 s | 240 s |
| Normal use, every 30 s | 20 s | 80 s |
| After a possible wake | 5 s | 20 s |

[[crates/scribe-client/src/remote_connection.rs#next_probe_budget]] samples wall time every three seconds because [Rust does not guarantee that `Instant` includes suspend time](https://doc.rust-lang.org/std/time/struct.Instant.html). A gap of at least 12 seconds triggers the wake probe. A missed deadline retires the stream: [Tokio's framed reads are not safe to cancel and restart mid-frame](https://docs.rs/tokio/latest/tokio/macro.select.html#cancellation-safety).

For a non-displaced desktop, [[crates/scribe-client/src/main.rs#run_reader]] acknowledges the first `WindowList` to the watchdog only after [[crates/scribe-client/src/ipc_bridge.rs#InboundSender#wait_applied]] sees both an empty queue and an idle parser. Time spent waiting for publication counts against the probe deadline, even after the reply arrives. The reader does not wait for a GPU paint. Later probes do not wait for the drain. On a connected remote desktop, [[crates/scribe-client/src/main.rs#TerminalView#stream_session]] refreshes the subscription without requesting another replay when an attached pane keeps its cached size and no window-size restoration is pending.

### Connect Picker

The command palette's "Connect to remote machine…" action () opens the GPU-overlay  picker.

It lists the tailnet's machines — fetched by a local `ListRemotePeers` request — with a manual-entry field, then the chosen peer's window list (, workspace names and session counts) plus a "New window" option.

[[crates/scribe-client/src/main.rs#spawn_remote_picker_client]] sets `SCRIBE_REMOTE_WINDOW` to the selected id or a fresh id for New window and clears `SCRIBE_REMOTE_TAKEOVER`. The host decides whether an existing window allows a shared join or shows lost control. Only explicit reclaim requests takeover. The picker shows attached counts and route-specific failures. See [[client#GPUI Remote Tailnet Surface#GPUI remote connect picker]].

Feature 014 merges a "Local network" source into the same picker.  requests both peer lists (`ListRemotePeers` + `ListLanPeers`) and feeds them via  / ; the two are merged into s by machine name, each tagged with the  it dials over ("Local network" vs. "Tailscale" from ). A confidently name-matched dual-reachable machine appears once with the direct LAN path preferred (FR-008), while unmatched peers may appear once per transport, each labeled. An incompatible LAN advertisement stays visible as a disabled row with both protocol versions and machine-specific update guidance; it cannot produce a dial intent and does not consume a compatible same-name Tailscale row (FR-014).  returns a  whose `ProbeWindows` / `Attach` / `NewWindow` variants now carry the chosen transport;  routes a LAN choice through  and  →  (setting `SCRIBE_LAN_DIAL`), which runs the full TLS + device-approval gate. Manual `host:port` entry is retained for both transports.

### Displaced and Lost Control

When the server sends `WindowTakenOver`,  builds a : the last frame is dimmed and frozen under a banner naming the new controller's device, with one-action reclaim.

This frozen path is what take control means between desktops: an exclusive takeover, or the owner switching from share back to take control, which detaches every remote participant. A shared join keeps every machine live and drives the roster instead.

Reclaim is one redial. A displaced connection is no longer the window's, so [[crates/scribe-client/src/main.rs#TerminalView#reclaim_window]] clears the banner, marks the reclaim and ends the stream on purpose through the sink's `redial`, at once even when nothing is being sent; [[crates/scribe-client/src/main.rs#redial_for_reclaim]] then gives that request one dial at once on any transport, and that dial's `Hello` alone claims the window with `takeover = true`. The session list rebuilds the window as it does after a server upgrade. The handshake spends the request, so a window lost again on that same connection can be taken back again. A reclaim whose dial never reaches its handshake is dropped and handled as an ordinary outage, and a claim that loses to another machine displaces this client again, which re-raises the banner. Before 2026-12-18 the GPUI client sent a control claim here, which the server honoured only in the since-removed take-turns mode, so a displaced window could not be taken back under the default mode.

#### A share that ended

When a window is lost because its share ended, the banner gives the reason instead of naming a controller nobody is, and its one action fits: reopen a window the owner left, close one that is gone from the host.

| `ShareEnded` reason | Headline | Enter or click |
|---|---|---|
| `OwnerClosed` | Sharing ended — the owner closed the window | Claims the window again; its sessions kept running |
| `WindowClosed` | This window was closed on the owning machine | Closes this window; the host no longer has one under its id |
| `ModeChangedToSingleController` | Controlled by the owning machine | Takes control back |

[[crates/scribe-client/src/remote_connection.rs#RemoteGate#admit]] treats `ShareEnded` itself as the loss of the window, because hosts from before 2026-12-24 sent nothing after it when their own window closed and the remote went on typing into nothing. The `WindowTakenOver` that follows keeps the reason. The host calls its own client "this machine", which on a remote window's banner is replaced by the name this machine knows the host by.

`WindowClosed` covers a window that was killed and one whose last workspace was moved into another window. The host does not say which, so the banner says nothing of the sessions.

A client built before 2026-12-24 shows the older "Controlled by" banner for all of these. On a killed window its Enter claims an id the host has forgotten, is listed no sessions, and closes, as for a last shell that exited while it was away; nothing is started or left on the host.

A share can also go on without the owning machine's client ([[server#Remote Control#Sharing#When the owning machine's view goes]]). Then only the roster changes, and [[crates/scribe-client/src/share.rs#ShareChrome#apply_roster]] says so with a transient hint.

### Opening local Scribe from a remote window

On macOS a remote window's process offers two ways to this machine's own Scribe, because the Dock click meant for Scribe can land on it.

A remote window is a separate client process of the same bundle, so LaunchServices lists it as a second Scribe instance and, with no local client running, hands it the "open Scribe" event. GPUI reports that event only while the app has no visible window. [[crates/scribe-client/src/app_shortcuts.rs#open_local_client_on_reopen]] therefore opens the local client when the remote window is minimized and [[crates/scribe-client/src/remote_dial.rs#local_client_is_running]] finds no singleton owner; with one running, the click was for the remote window and nothing is spawned. [[crates/scribe-client/src/app_shortcuts.rs#register_remote_window]] adds "Open Local Scribe" to the Dock menu, which works with the window visible. Both call [[crates/scribe-client/src/remote_dial.rs#open_local_client]], which starts a plain client without the dial variables and lets the terminal singleton make it the owner or a focus request.

A plain click on the icon while the remote window is visible still only raises that window. Changing that needs the reopen event with visible windows, which the pinned `gpui_macos` drops, or remote windows hosted inside the main client process.

### Shared Viewer and Control

A machine attached to a shared window stays live and types like every other. The roster arrives as `ShareRoster` and drives the roster panel and the presence badge.

[[crates/scribe-client/src/share.rs#ShareChrome#apply_roster]] stores the incoming roster as a [[crates/scribe-client/src/share.rs#ShareState]], and the seat `Welcome.participant_id` named tells a guest from the owner. Nothing in a shared window holds input back; the only suppression left is per session, for one a phone controls.

[[crates/scribe-client/src/share.rs#ShareChrome#end]] surfaces a `ShareEnded` notice when the owner ends the share.

### LAN Dial

The one remote dial, built as feature 014's LAN path: when a dial hook names a peer, by either route, the client dials `host:port` over mutual TLS and runs the `LanHello` handshake before any `Hello`.

 reads the env;  obtains this machine's own  — the client uses the `scribe-remote-core` identity and TLS layer the server accepts with, rather than a separate stack, and does not link the `scribe-server` crate — and builds the  that presents it. Crucially the identity is FETCHED from this machine's own local server over the local-socket-only  exchange () and rebuilt via , never reading the OS keyring from the client binary: on macOS the keyring's legacy `SecKeychain` per-item ACL trusts only the creating binary (`scribe-server`), so a cross-binary key read is denied and the server stays the sole keychain accessor. Any fetch failure (server down, identity unavailable, malformed reply) fails closed to a `ConnectionFailure` outcome, so the dial never proceeds without a valid identity.  drives the connection:  runs the TLS connect + `LanHello` (bundled as a ),  completes the first attach, and  hands the split TLS stream to the transport-agnostic session loop shared with the tailnet path.

[[crates/scribe-client/src/main.rs#dial_remote]] reports `LanApprovalPending` while the host waits for a decision. Only an accepted handshake reaches `Hello`. LAN and Tailscale follow the same [[client#Remote Control#Reconnect State Machine|disconnect behavior]] after admission.

### LAN Approval Prompt

The owning side of feature 014: when this machine's server holds an unknown LAN device pending approval, this client renders a GPU-overlay dialog showing the device's fingerprint before any data flows (SEC-001, UX-002).

 receives `::LanApprovalRequest` and builds a  () naming the requesting device, its fingerprint words, and the trusted network it arrived on, with equally prominent Approve / Decline. When the advertised name collides with an already-trusted device the dialog adds the `name_collision` informational hint ("approve only if you recognize this one").  turns the  into a `::LanApprovalDecision` echoing the request id, routed to the local server by .  and the keyboard / click / hover handlers drive the dialog; at most one is in flight at a time.

## Selection

Text selection in  supports three modes: Cell, Word, and Line. Coordinates are absolute grid positions.

Cell selects individual characters. Word boundaries include alphanumeric, underscore, dash, dot, slash, tilde, at, plus, percent, hash, question, ampersand, and equals, and double-click word scans cross WRAPLINE-connected rows so soft-wrapped paths or commands stay contiguous. Line mode follows WRAPLINE flags for logical lines.  converts mouse pixel coordinates to grid positions, subtracting tab bar height and prompt bar height (position-aware) before dividing by cell size. During an active drag,  clamps points that stray into prompt-bar chrome or outside the pane back to the nearest visible terminal cell so the last visible row still highlights.

### Smart Selection

Smart Selection extends click selection with configurable semantic regex matching over the visible wrapped logical line.

 compiles the global `terminal.smart_selection` rules and maps regex byte ranges back to terminal grid cells. A candidate must contain the clicked cell. For each rule, the longest containing match is kept; the final selected candidate comes from the highest precision class with any match, then the longest match in that class.  reuses normal `SelectionRange` highlighting and copy-on-select behavior.

Built-in recognizers come from  and are restored via `terminal.smart_selection.reset`. The defaults include a `whitespace_word` fallback at VeryLow precision, while higher-precision recognizers (paths, URIs, emails, quoted strings, namespace identifiers) still win when they match.

The default activation is quad-click, preserving double-click word and triple-click line selection. When activation is set to double-click, Smart Selection replaces ordinary double-click word selection and falls back to word selection only when no rule matches. Shift still bypasses mouse-reporting applications before local selection starts.

Right-click context menus run Smart Selection at the pointer. Matching rules with actions add explicit menu items; selection alone never executes them. Action parameters support iTerm2-style legacy substitutions (`\0`, `\1`-`\9`, `\d`, `\u`, `\h`, `\n`, and `\\`) and interpolated strings such as `\(matches[0])`, `\(path)`, `\(user)`, and `\(host)`.

### Scroll Adjustment

Selection coordinates are adjusted when PTY output or resize shifts grid content via `history_size` delta.

 shifts the active selection and drag anchors.  handles saved selections on background tabs. Selections that move past `topmost_line` are cleared.

## Scrollbar

An overlay scrollbar in  that fades in on scroll and fades out after 1.5s of inactivity.

Width animates on hover via lerp expansion. The hit zone is 3x the visible width for easy targeting. Drag-to-scroll computes offset from mouse delta relative to track height. Fade-out duration is 0.3 seconds.

The pure module has a second consumer: the settings window's content pane reuses the same fade state, thumb geometry, and pointer gestures — hover widen, click-to-jump, and thumb drag — as its page-length affordance, counting whole pixels as its scroll unit. Its render pass goes through `build_scrollbar_render` with no command marks, because that is where the module drives the hover width target. See [[lat.md/settings#Settings#GPUI Settings Window#Console presentation]].

### Prompt Mark Indicators

Each `::command_records` entry renders as a 2px scrollbar tick at `abs_pos / (history_size + screen_lines)`, coloured by command status: neutral for `Unknown`, theme-derived hues for `Success`/`Failure`.

`command_records` (a `Vec<CommandRecord { abs_pos, status }>`) supersedes the old flat prompt-mark list. OSC 133 `D` exit codes now reach the client: `::PromptMark` carries `exit_code`, and `handle_prompt_mark` runs the A→D state machine (`A` opens an `Unknown` record; `D` resolves the most-recent open one — exit 0 `Success`, non-zero `Failure`, absent stays `Unknown`, never falsely `Failure`). The authoritative, accessible cue is a non-colour glyph (`✓`/`✗`/`?`) in the  (`Pane::last_command_status`); the scrollbar colour is a redundant secondary hint.

Records are stored as absolute scrollback positions (lines from the very top of scrollback, 0 = oldest). When scrollback shrinks — via `::TrimScrollback` during AI redraw epochs, or natural overflow at the configured `scrollback_lines` cap — surviving rows shift down in absolute index. `handle_trim_scrollback_event` calls  to keep indicators aligned with their original command rows (each record's `abs_pos` shifts; per-record status preserved); the scrollbar render path additionally clamps any residual stale abs to the track bounds so a mark from a not-yet-shifted shrink path cannot draw outside the track. On reattach/cold-restart `command_records` starts empty (replay reproduces cells, not OSC 133 callbacks) — historical rows show no status rather than a fabricated one.

## Dividers

Pane split dividers in  are 1px solid quads with a 4px hit tolerance for drag resize.

Focus borders are rendered as 2px accent-colored quads on the focused pane's leading edge. Workspace focus borders render as four thin quads around the entire workspace rect.

## AI Indicator

The  tracks per-session AI state with pulsing border animations.

The shared animation loop uses a generation token per spawned thread, so fast stop/start cycles from AI pulses, scrollbar fades, or stalled-sync recovery retire older timer threads instead of letting them keep emitting `AnimationTick`. The AI-pulse contribution is additionally bounded by a  so a long-lived AI state cannot keep the loop alive — and the GPU busy — indefinitely.

Priority order: PermissionPrompt > WaitingForInput > IdlePrompt > Error > WaitingForBackground > Processing. Each state has configurable color, pulse frequency, tab indicator, and pane border settings. Error state decays over a timeout. Attention states (IdlePrompt, WaitingForInput, PermissionPrompt) clear on keystroke. Both `IdlePrompt` and `WaitingForInput` share the same `waiting_for_input` indicator config (color, pulse, timeout). `WaitingForBackground` has its own `waiting_for_background` entry, a steady orange by default; it is not an attention state, so a keystroke never clears it, and a configured pulse follows the bounded attention envelope.

Tab inline context % is gated via ; see  for the gating rules and rendering details. The percent itself lives in a parallel `last_contexts` map alongside `detected_providers`, so a border-clear (stale-Processing prune, attention-state keystroke clear, Error decay) does not drop it — see . The map is cleared explicitly on session removal and on conversation change via , called from .

On reconnect, active AI state is populated from `SessionInfo.ai_state` during handle_session_list so indicators appear immediately without waiting for the per-session `AiStateChanged` messages from the server's `send_stored_metadata` path. `SessionInfo.ai_provider_hint` is restored separately so clipboard cleanup and other provider-aware behavior survive reconnect even when no visible indicator should be shown. When available, `SessionInfo.ai_state.conversation_id` is also used to seed per-pane AI resume bindings so restored windows attempt targeted resume of prior provider sessions.

### Pulse Envelope

Pulse lifetime is decoupled from AI-state lifetime so a stuck or idle session cannot pin the shared 30 fps redraw loop — and the GPU — forever.

The policy gate is , consulted by both `needs_animation` (whether the shared loop may retire) and `animated_color` (pulsing vs. a steady resting colour). Attention states (`IdlePrompt`/`WaitingForInput`/`PermissionPrompt`) pulse for a bounded window after entry, then rest while still tracked and visible; they still clear instantly on keystroke. `Processing` pulses only while *alive* — within an idle window of the last liveness signal. Liveness is a state edge or fresh PTY output recorded via , fed from .

A genuinely-working session keeps re-arming the envelope across hook-silent tool calls; a hung AI on a still-open PTY goes silent, the pulse rests, and the loop retires to winit `ControlFlow::Wait` at zero GPU. When output resumes for a rested session the loop is restarted from `handle_pty_output`. Envelope durations are `ATTENTION_PULSE_SECS` and `PROCESSING_IDLE_PULSE_SECS` in .

#### Stale-State Clear

A rested pulse still shows its state's *colour*. A crashed or killed AI would otherwise show a stale `Processing` border forever: it can never fire its own terminal hook, and the server supervises only the shell.

 removes any `Processing` state with no liveness (hook edge or PTY output) for `STALE_PROCESSING_CLEAR`. It uses a wall-clock map (`last_activity_instant`) rather than the f32 animation clock, which freezes once the loop retires — the very case this must still catch. The client calls it lazily from : zero cost until something is stuck, and resolved before the indicator is observed (the user returning wakes the loop). Only `Processing` is cleared — attention states legitimately persist until the human acts — and `detected_providers` plus `last_contexts` are preserved so provider-aware clipboard cleanup survives and the context % stays visible in tabs and prompt bars, mirroring reconnect.

#### Occlusion Gating

A fully hidden window shows nothing, so keeping the pulse — and the redraw loop — alive for it is pure waste.

 tracks winit `WindowEvent::Occluded` in `window_occluded`; `handle_animation_tick` ANDs `!window_occluded` into `ai_animating` so the loop retires while hidden and re-arms on un-occlude.

This is deliberately gated on occlusion, **not** focus: the AI pulse exists to be noticed in a background, unfocused window, so suppressing it on unfocus would defeat its purpose. winit 0.30 only reports `Occluded` on X11/macOS (Wayland/Windows never fire it), so this is a best-effort optimisation; Layer 1's envelope still bounds the loop everywhere regardless.

### processing_pulse_rests_after_idle_window

Verifies the core GPU-bug fix: a `Processing` state pulses when fresh, but after `PROCESSING_IDLE_PULSE_SECS` of no activity `needs_animation` returns false so the shared redraw loop can retire.

### processing_activity_rearms_pulse

Verifies that `note_activity` (the PTY-output liveness signal) re-arms a rested `Processing` pulse, and that it rests again after renewed silence — the genuinely-working vs. hung distinction.

### state_edge_rearms_pulse

Verifies that a repeated `Processing` state edge via `update` re-arms a rested pulse, confirming state edges are a liveness signal alongside PTY output.

### attention_pulse_rests_after_window

Verifies that an attention state (`WaitingForInput`) pulses when fresh and rests after `ATTENTION_PULSE_SECS`, measured from entry rather than from activity.

### stale_processing_is_cleared

Verifies that `clear_stale_processing` removes a `Processing` state with no liveness for `STALE_PROCESSING_CLEAR`, reports the clear, and preserves `detected_providers` so clipboard cleanup survives.

### fresh_processing_not_cleared

Verifies that `clear_stale_processing` does not remove a just-updated `Processing` state and reports no clear.

### stale_attention_state_not_cleared

Verifies that a long-idle attention state (`WaitingForInput`) is not hard-cleared, confirming the clear is scoped to `Processing` so "waiting for you" indicators persist until the human acts.

### activity_rearms_stale_processing

Verifies that `note_activity` resets the wall-clock staleness timer so a Processing state that showed a sign of life before the prune is spared.

### Context Survives State Clears

Context-window percentage is tracked separately from transient AI state so UI clears do not hide still-current context pressure.

#### context_survives_stale_processing_clear

Verifies that a stale `Processing` clear removes the transient state while preserving the last context percent for the tab suffix.

#### context_survives_attention_keystroke_clear

Verifies that keystroke-driven attention-state clearing preserves the last context percent and allows the tab suffix to reappear.

#### clear_context_wipes_for_conversation_change

Verifies that an explicit context clear removes the stored percent when the pane moves to a different conversation.

#### context_remove_clears_last_context

Verifies that removing a session also removes its stored context percent so no stale tab suffix survives session teardown.

## Desktop Notifications

Desktop notifications fire on `Processing → attention` AI state transitions. Delivery goes through a cross-platform dispatcher so  talks to one channel regardless of OS.

`WaitingForBackground` is not an attention state, so a run that parks on background work never notifies; its wake-up turn is `Processing` again, and that turn's settle does.

 stores the previous `AiState` per session and is called from `handle_ai_state_changed` before the `AiStateTracker` update. When a `Processing → attention` transition is detected (`IdlePrompt`, `WaitingForInput`, `PermissionPrompt`), a `NotificationPayload` is returned and  checks focus suppression based on : `WhenUnfocused` suppresses when the window is focused regardless of tab, `WhenUnfocusedOrBackgroundTab` only suppresses when both the window is focused and the session is the active tab, and `Always` never suppresses for focus reasons. The notification summary includes the workspace name or project root basename and the state label (Ready, Waiting for input, Permission required). The body carries the user's last submitted prompt text from `pane.latest_prompt`.

### Cross-Platform Dispatcher

 is started alongside the IPC thread in `resumed` and returns an `mpsc::UnboundedSender<NotifReq>` stored on `App.notification_tx`.

The sender always exists; main.rs has no `#[cfg(target_os = …)]` gates for notifications. Platform divergence lives entirely inside the `notification_dispatcher` directory — `linux.rs` (raw `zbus`) and `macos.rs` (`notify-rust`) — and both export the same `spawn(proxy) -> UnboundedSender<NotifReq>` shape, mirroring the `winit::platform_impl` / `wgpu::hal` pattern of OS-protocol abstraction.

The dispatcher receives  variants: `Show` from `maybe_fire_notification`, `Close` from  on session exit and `AiStateCleared`, and `Shutdown` from  on the terminal exit paths. `ShowReq::new` and `NotifReq::close` hide Linux-only payload fields from non-Linux builds so macOS only carries the data its backend uses.

### Linux Backend

 runs a single long-lived dispatcher thread that owns one D-Bus session-bus connection for every notification this client ever fires.

The thread runs its own single-threaded tokio runtime, opens a `NotificationsProxy` (generated by `#[zbus::proxy]` from ) against `org.freedesktop.Notifications`, and subscribes once to the `ActionInvoked` and `NotificationClosed` signal streams. The main loop `tokio::select!`s between the request channel and those two streams. Repeated state changes for the same session reuse `replaces_id` from a `session → notification id` map so the daemon atomically swaps an existing toast in place — no stacked toasts under `condition = "always"` and no thread or D-Bus connection accumulation under `timeout_mode = "never"`.

`ActionInvoked` looks up the toast id in the reverse map and sends `UiEvent::RunAction { FocusSession }` through the `EventLoopProxy`. `NotificationClosed` removes the entry from both maps when the daemon retires a toast. `NotifReq::Close` calls `CloseNotification(id)` to dismiss stale toasts proactively; `NotifReq::Shutdown` closes every live notification before the loop exits.

This replaces the earlier per-notification `std::thread` + `notify-rust` `wait_for_action` pattern, which leaked one OS thread and one D-Bus connection per fired notification under the `condition = "always"` + `timeout_mode = "never"` combination. `notify-rust` is dropped from the Linux dependency set; raw `zbus` handles the `Notifications` interface directly. Linux intentionally skips `request_user_attention` because on X11 the urgency hint can become a second shell-level "`<app>` is ready" notification on top of the explicit desktop notification. The tracker also suppresses Linux bell-driven urgency for two seconds after an AI notification from the same session so BEL does not immediately cover the richer D-Bus toast with the generic shell fallback.

Linux notification expiry is configurable through : `system_default` maps to `expire_timeout = -1` (server default), `custom` maps to `timeout_secs * 1000`, and `never` maps to `expire_timeout = 0` (resident until dismissed). The dispatcher passes the resolved value straight through to the `Notify` D-Bus call.

### macOS Backend

 runs the same dispatcher loop shape as Linux but services each `Show` request with a synchronous `notify_rust::Notification::show()` call against `NSUserNotification`.

`Close` and `Shutdown` are no-ops on macOS because `notify-rust` exposes no programmatic dismiss path — the system retires toasts on its own timeline. Click-to-focus uses a focus-on-activate fallback: `set_last_notified` records the session ID when a notification fires, and when macOS activates the app after a click, the `Focused(true)` handler calls `take_pending_focus` to consume the pending session and dispatch `handle_focus_session`. A 30-second expiry window prevents stale notifications from switching tabs. While an update is already announced in the window title, non-update `request_user_attention` calls are suppressed so macOS does not keep resurfacing the update-ready text for unrelated AI notifications or bells. macOS ignores the timeout-mode config because `notify-rust` cannot set banner lifetime there; the Notifications settings page instead offers a shortcut to the system Notifications pane so the user can choose the persistent style for Scribe themselves.

### FocusSession Routing

The  `FocusSession` variant routes through the existing automation dispatch path on both platforms.

`execute_automation_action` calls `handle_focus_session`, which looks up the session via `session_to_pane`, switches workspace and tab, and raises the OS window with `focus_window`. Notification settings are configurable in the settings window under the Notifications page.

## Prompt Bar

A per-pane bar that tracks the user's most recent AI prompts as a flat edge-to-edge strip at the top or bottom of the terminal content. This heading described the deleted winit renderer.

See [[client#GPUI Prompt Bar]] for the live mechanism — the pane's [[crates/scribe-client/src/prompt_bar.rs#PromptBarData]] wrapping [[crates/scribe-common/src/protocol.rs#SessionPromptState]], keyed per session in [[crates/scribe-client/src/main.rs#AiChrome]], and persisted across a cold restart via the launch record described in [[client#Window State#Cold Restart Restore Store]].

## Split-Scroll

Pins the live terminal bottom while scrolled up in AI panes, so users can compose prompts while reading earlier output.

When `scroll_pin` is enabled (default `false`) and the user scrolls up in a pane with a detected AI provider (), the viewport splits into a top portion (scrollback at the user's offset), a 1px divider, and a bottom portion (live terminal at `display_offset=0`). State is stored as `split_scroll: Option<SplitScrollState>` on . The  holds the computed `pin_height`. Alternate-screen TUIs are excluded: Scribe clears `split_scroll` whenever a pane enters `ALT_SCREEN` or otherwise stops being eligible, because stitching scrollback together with a live full-screen UI reintroduces clipped prompt backgrounds, broken animation, and row-position artifacts.

The bottom portion height is fixed-size in : `AI_PROMPT_BLOCK_ROWS` (8) rows clamped to `[3, screen_lines - 3]`, sized to fit the typical AI prompt UI block (status line, permission/help hints, input box). The pin's *contents* are then translated downward by  so the cursor row lands at the last row of the screen content area, regardless of where it sits naturally in the live grid. Without translation, an AI tool that draws the prompt in the upper half of the live screen (e.g. after a fresh launch or terminal resize) would have its cells filtered out by  and disappear while scrolled.

Translation works because AI tools generally render top-down and leave the rows below the cursor empty (or fill them with idle UI like the input row's bottom border). Shifting every live cell by `(screen_lines - 1 - cursor_line) * cell_h` puts the cursor at the bottom of the pin region; rows naturally above the cursor stack upward into the pin and rows naturally below the cursor are pushed off-screen. When the cursor is already on the last live row the shift is zero, so split-scroll falls back to its original behavior. Trim handling still calls  with the dropped-row count after each `::TrimScrollback` so prompt-jump and scrollbar markers stay correct.

Before converting pin rows into pixels,  checks the live view's `WRAPLINE` flags around the cursor-anchored boundary `cursor_line - pin_rows + 1` and expands the pinned region upward when that boundary would land inside a soft-wrapped logical line. The expansion stops once the boundary reaches the wrapped line's first row or the top portion would drop below three rows.

Rendering uses a dual-render approach in `build_all_instances`: the terminal is rendered at the current `display_offset` (scrollback) and the instances are filtered to the top portion's Y range; then `display_offset` is temporarily set to 0 (live), rendered again, the live cells are translated by `live_cell_y_translation`, filtered to the bottom portion, and the offset is restored. Selection highlighting is applied to each half before filtering, using the scrollback half's saved `display_offset` and the live half's zero offset, so selections remain visible while split-scroll is active. Chrome (divider + jump button) is rendered by .

Typing while split-scrolled sends keystrokes without snapping to bottom. Pressing Enter (`\r`) snaps to bottom and clears `split_scroll`. Paste always snaps. Every pane with `display_offset > 0` shows the same 30px jump control, whether or not its provider enables split-scroll. It stays beyond the overlay scrollbar's widened hit zone, uses the terminal surface with a subtle border and accent arrow-to-baseline, brightens on hover and press, and hides when the canvas is too small. In a split it docks in the top portion; otherwise it docks in the pane's bottom-right. [[crates/scribe-client/src/main.rs#TerminalView#jump_button_accessibility]] places a native Button over that paint so pointer, keyboard, and assistive activation share [[crates/scribe-client/src/main.rs#TerminalView#activate_jump_button]]. A held press owns motion before the PTY reporter, and [[crates/scribe-client/src/main.rs#TerminalView#update_jump_hover]] rechecks the level-triggered hover on both motion and the existing idle tick, so its visual state cannot stay stale while scrolling or resizing under a resting pointer. Scroll activation and deactivation is managed by the free functions `update_split_scroll` and `reconcile_split_scroll`, which check `display_offset`, `scroll_pin` config, AI provider detection, and alternate-screen mode.

## Status Bar

The status bar is rendered at the bottom of the window with segments for connection status, command status, workspace info, CWD, git branch, session count, time, and system stats.

The status band reads `appearance.status_bar_height` (default 36px) once at startup and on every chrome-geometry reload, so its border-box height, startup reservation, and flex-grown grid cutover use one live metric. The settings gear renders at the band's far right and opens the settings window on click — the pointer-based settings entry point, moved out of the titlebar. Beside it, a balance button (`⊞`) renders whenever the window holds two or more panes and resets every workspace-region and pane split to equal space via [[crates/scribe-client/src/main.rs#TerminalView#equalize_layout]]. Update availability and progress also render here, centered in the empty span between the left and right segments — see  — so the CTA stays visible on narrow windows and steps down to a shorter `↑ Update` label, then disappears entirely, only when the empty span cannot hold it. The update CTA, balance button, and gear use full-band hit targets clipped to the configured bar. Clicking the update segment opens the in-app confirmation dialog. On a narrow window the right side yields before the controls do: the sparklines shorten to a four-bar floor, then sections drop from the right (see [[client#Client#GPUI Client Spike#GPUI Status Bar Port]]), and the balance button and gear stay in the corner.

Connection is indicated by a green/red dot. Transient connection and pane status messages (input refused, reconnect reasons, denied-frame errors) are not rendered at all — internal plumbing noise is kept off the user surface; [[crates/scribe-client/src/main.rs#log_window_status]] logs them at WARN, requests a repaint, and keeps no string. A command-status glyph (`✓`/`✗`/`?`) sits next to the dot, reflecting the focused pane's most recent command outcome from shell integration (Success/Failure/Unknown); it is the authoritative non-colour cue and stays hidden until the first command resolves. When env-persistence is enabled and the focused pane's `::env_status` is `Some(Degraded { .. })`, a `⚠` (U+26A0) warning glyph in the palette's warning slot renders immediately to the right of the command-status indicator (see ); `None` and `Some(Active)` render nothing. The glyph's hover tooltip directs the user to retry from Settings → Terminal → General. Workspace name appears when multi-workspace. The focused pane's remote host overrides the local hostname when shell integration emits session context, and tmux session names render as a separate accent segment. Stats include CPU sparkline, memory percentage, GPU sparkline (Linux only), and network sparklines.

### Remote Control Surfaces

Feature 013 (T022) adds two owning-machine remote indicators to the left side, between the env-warning glyph and the workspace name — see .

A persistent subtle `⇅` (U+21C5, dimmed) shows while this machine allows remote control (`remote.enabled`, FR-009a). While a remote peer controls any window, a prominent accent segment names the controller(s) and window counts (e.g. `laptop-2 controls 1 window`, FR-009b) built by , whose hover tooltip lists each device with its account. Both fields live in  on .

The controller list is fed by polling the local server's window list every  (2s) while `remote.enabled`:  issues `::ListWindows`, and  caches the windows with `controller = Some` from the `::LocalWindowList` reply. Because the list comes from the server, it covers remotely-created windows that never had a local client (SC-006). The [[client#GPUI Overlays#Window Manager|window manager]] opens such a window on this machine. Controlling-side (remote-dialed) windows suppress both surfaces, and disabling remote clears the cache via .

Feature 014 (T025) adds a transport indicator on the CONTROLLING side: a controlling-side window carries the  it dials over on `::remote_transport`, and `::remote_transport` renders a persistent right-side `⇅ Local network` / `⇅ Tailscale` segment via , so the user always sees which path a controlled window uses (FR-009). An owning or ordinary local window leaves it `None` and renders nothing. A remote window names the dial address instead of `local` unless the shell reports a further SSH hop. It omits this device's CPU, memory and network readings so they cannot be mistaken for host metrics.

Feature 015 adds a shared-window presence badge on the connecting side, fed by the roster: while a  has two or more participants, a  on  renders a badge naming the attached count and current holder (), whose hover tooltip lists the roster one machine per line, so every participant sees who is attached and who is driving (FR-008). It clears when the share drops to a single machine.

## System Stats

The  refreshes every 2 seconds via sysinfo. CPU and network history are kept in rolling buffers (16 and 8 entries) for sparkline rendering. GPU detection on Linux reads AMD sysfs or NVIDIA sysfs/nvidia-smi.

Those caps are the graphs' full length: `status_bar`'s `CPU_SPARK_WIDTH` and `NET_SPARK_WIDTH` paint one bar per entry and must match them, so the 2 s refresh puts 32 s of CPU and GPU history and 16 s of each network direction on the band. A narrow window paints only the newest bars ([[crates/scribe-client/src/status_bar.rs#fit_right]]).

On Linux, network throughput prefers default-route interfaces from  before falling back to all non-loopback interfaces. This avoids double-counting Docker bridge and veth traffic in the status bar.

## Dialogs

In-app GPU-rendered overlay dialogs for confirmations, updates, and context menus.

### Close Dialog

The close dialog depends on where the sessions run. Local windows offer Quit Scribe, Kill Window and Cancel. Remote windows offer Disconnect and Cancel, with Cancel focused by default.

[[crates/scribe-client/src/main.rs#TerminalView#open_disconnect_dialog]] identifies the host and explains that sessions stay there. Disconnect cancels only this window's connection, including a pending dial, and exits without sending `CloseWindow`, `CloseSession` or `QuitAll`. No server acknowledgement is needed. A displaced window can disconnect without reclaiming control.

The disconnect dialog takes priority over a pending prompt without answering it. Backdrop clicks stop at the dialog. The GPUI test `remote_disconnect_can_cover_a_prompt_without_answering_it` checks that Escape restores the prompt and that confirming Disconnect requests local exit with no outbound command.

The local actions are scoped differently once the ack lands: Quit Scribe ends the whole client, Kill Window destroys the one window it was raised on and leaves its siblings running. See [[client#Client#GPUI Window Lifecycle]].

#### A shell on its way keeps the window

A window closes when its last shell ends, unless a shell it asked for is still starting. The server ends every session of a closed window, so closing would destroy that one too.

[[crates/scribe-client/src/main.rs#close_emptied_window]] decides it at the exit, again whenever such a create is refused or cancelled, and after a redial once the first list has filled the strip. So a window left with no shell to come does close, and it asks for no first shell on its way out. That the window has been emptied is forgotten when a shell arrives. Kept, it closed the window for good, saved layout included, when a crashed server later came back with no sessions. A shell that answers a cancelled create does not count. The reader forgets it before it claims the answered create, and the check asks for waiting creates first, so the view cannot close the window over a shell the strip does not list yet. No create is admitted until the close is queued, so none is started only to be ended with the window (`no_create_slips_in_ahead_of_an_emptied_windows_close`). An error that names no create may be the refusal of any that was sent and unanswered then, cancelled ones included, so none of those is waited for. One still in the outbound queue has been seen by no server and is waited for ([[crates/scribe-client/src/ipc_bridge.rs#IpcSink#unless_awaiting_create]]). A window whose first shell never started stays open to show why. `a_window_waits_for_the_shell_it_asked_for` covers a split and a tab, answered and refused, `a_redial_settles_whether_an_emptied_window_closes` the redial and `an_unnamed_error_is_not_about_a_later_create`, `an_answered_create_does_not_keep_an_emptied_window`, `a_cancelled_create_that_was_refused_does_not_keep_the_window` and `a_create_sent_after_a_redial_keeps_the_window` the error. `a_window_that_once_waited_for_a_shell_survives_a_server_crash` covers the crash, `a_window_does_not_close_over_a_shell_that_is_being_filed` the check that meets the reader half way, `a_cancelled_shell_does_not_keep_an_emptied_window` the cancelled answer and `a_create_that_was_not_sent_yet_is_waited_for` the queued create.

When the last pane exits, a local window uses permanent close. A remote window leaves locally instead of asking the host to destroy a window.

### Update Dialog

Shows update-install and restart-required confirmations in a shared overlay, opened from the command palette or the centered status-bar CTA.

The update notification appears in the compositor window title rather than in the tab bar. Stable windows use `Scribe`, while `scribe-dev` windows use `devScribe`, yielding titles such as `devScribe - v{version} available - click below to update` when the centered bottom status-bar CTA is clickable and `devScribe - v{version} available` otherwise. If installation finishes with `CompletedRestartRequired`, the same overlay switches to a `Continue` / `Cancel` cold-restart prompt and the centered status-bar label stays clickable as `Updated! Restart required` so canceling does not strand the user.
A remote window shows none of this: update state belongs to the machine it describes ([[server#Server#Updater#Updates stay on the owning machine]]). Approving that deferred restart spawns a detached helper mode of the client binary, then sends `QuitAll` so all client windows flush their restore snapshots and exit. The helper stops those processes, performs the platform cold restart, and launches one fresh client so normal cold-restore fan-out recreates the remaining windows.

### Context Menu

Right-click overlay with Copy (if selection active), Paste, Select All, Open URL (if hovering a URL), and Open File (if hovering a path). Items are rendered as GPU quads with hover highlight.

### Paste Confirmation Dialog

An opt-in confirmation that gates a risky paste before any byte reaches the PTY (spec 011). Off by default via `terminal.paste_confirmation`; fires only when the focused pane has not enabled bracketed paste.

 is a pure classifier returning  — `Some` when the text has a line break (`\n`/`\r`) or a non-tab control/escape byte (C0 except tab/LF/CR, DEL, C1), else `None`. The gate in  consults it after `prepare_paste_target`, and only when `terminal.paste_confirmation` is set and the target is unbracketed; the disabled flag short-circuits first so an off configuration takes the exact prior path (zero added cost). Keybinding and context-menu paste both flow through `send_paste_data` (gated); middle-click `perform_primary_paste` now routes through it too, gaining the gate and >4 KiB chunking. Drag-and-drop file insertion and the context-menu "Run command" action use  so they stay ungated (FR-013).

 is a sibling of the close/update/clipboard dialogs sharing the same `DialogLayout` / `DialogRenderer` / `CellInstance` pipeline. It parks the raw paste text plus the resolved  and shows a reason line (line count / control-character count) above a caret-escaped preview — control bytes render as `^[`, `^M`, or `\u{NN}` so the preview can never drive the terminal (FR-005 / SC-008). Two buttons: **Cancel** (index 0, default focus, also Esc) and **Paste** (Enter on focus; Tab cycles). On Paste,  delivers the parked bytes verbatim through the shared  tail (byte-identical to the disabled path), or drops safely if the parked session has closed; the parked decision is honored even if the setting is toggled off while the dialog is open. Cancel sends nothing. No protocol/IPC change — the content and the bracketed-paste signal are both client-side.

## URL Detection

The  scans visible terminal content for URLs (https, http, ftp, file, mailto, ssh, and telnet schemes) and file-system paths.

Soft-wrapped rows are joined by `WRAPLINE` before scanning so a link split across terminal rows remains one clickable span. Trailing punctuation is stripped respecting bracket pairs. Detected spans are cached and invalidated on content change. Each span carries a `SpanKind` (`Osc8Hyperlink`, `Url`, or `Path`). OSC 8 hyperlinks take precedence over heuristic URL/path detection on overlapping cells (see  below).

An absolute path may follow a delimiter such as a quote, backtick, parenthesis, or equals sign. A bare relative path may start with an alphanumeric, `.`, `~`, `_`, or `-`, and a slash after any of those characters remains inside the path rather than starting a new absolute one — so `.impeccable/mocks/x`, `_private/x`, `-draft/x`, and `~alice/x` keep their leading character exactly like `src/main.rs` does, while the higher-priority `./`, `../`, and `~/` forms are matched first and never reach this branch. Backticks terminate both URL and path spans.

Every span also carries exact per-row geometry as s — spans are not rectangles, because a hard-break continuation row starts at its indent rather than column 0 and merged OSC 8 runs can have partial middle rows. Hit-testing (`contains_cell`), OSC 8 masking, and the hover underline all consume segments; the bounding `row`/`col_start`/`row_end`/`col_end` fields remain for identity comparison and ordering.

URL highlighting and the pointer cursor are only shown while the Ctrl modifier is held. On macOS the modifier is Cmd wherever these docs say Ctrl (GPUI's `Modifiers::secondary()`), because GPUI rewrites a Ctrl+left-click there into a right-click with the modifier cleared. The `ModifiersChanged` handler triggers a redraw and cursor update so visual feedback is immediate. Only the clickable span under the cursor is underlined; wrapped spans draw one underline segment per row (one quad per `RowSegment`). Ctrl+click opens the span via `xdg-open` on Linux or `open` on macOS. File paths support an optional `:N` line-number suffix; when present, `code --goto path:N` is tried first and `xdg-open` is the fallback. Relative paths are resolved against the pane's OSC 7 CWD, and `~/` is expanded using `$HOME`.

### Ctrl+Click in the GPUI Client

The GPUI shell's whole side of the surface: the hover rule, the pointing-hand cursor, and the click that opens. The detector above was ported with the client, but nothing called it — the feature was dead from the rebuild until this wiring.

[[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#link_at]] is the seam, a sibling of the smart-selection lookup for the same reason: [[crates/scribe-client/src/url_detect.rs#PaneUrlCache]] needs the live `Term` this type owns. The scan is lazy and the cache is invalidated from [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#make_content]] — the one place every path that can move a visible cell already funnels through — so an idle pane pays nothing and a pointer resting on a cell pays one scan. Rows are mapped through the same [[crates/scribe-client/src/viewport.rs#ViewportMap]] the selection uses. A pinned viewport still offers no links at all: the scanner reads the plain scrolled viewport and has no notion of the pin, so the lines it scanned behind the pin are not on screen and the pinned lines were not scanned.

One [[crates/scribe-client/src/terminal.rs#HoveredLink]] serves both consumers, so the rule can never cover a span a click would not follow. The render pass reads the pointer and the modifier straight off the `Window` instead of tracking hover state — both are already live there, so a hover that survives a repaint needs no state of its own to survive with it — and the result rides to the focused pane in [[crates/scribe-client/src/main.rs#FocusedPanePaint]] alongside the other three things only that pane gets. [[crates/scribe-client/src/terminal_element.rs#TerminalElement#paint_link_underline]] rules it one quad per row segment in each cell's own resolved foreground, sharing the resolved-cell bundle with the selection overlay so neither can draw against a different view of the cells; the pane wears `cursor_pointer()` for as long as the rule is drawn.

Inside `render_panes` the rule joins the three things that were already focused-pane-only — the recorded bounds, the find matches, the mouse selection — in one branch rather than a fourth repetition of `if placement.focused`, and it is `take`n out of an `Option` exactly as the pinned snapshot and the window's single IME slot are. The `with_cursor` / `with_scrollbar` / `with_ime` builders take the `Option` their fields already hold, so a pane that gets none of them says so in the chain instead of guarding each call.

Two repaints have to be asked for, because an idle pane bumps no generation and the redraw pump would never come round on its own. Ctrl going down or up is caught by an `on_modifiers_changed` listener on the *focus root* — gpui dispatches modifier changes down the focus path like key events, so a listener on the hovered-but-unfocusable grid band is never reached — and pointer motion notifies from [[crates/scribe-client/src/main.rs#TerminalView#move_over_grid]], gated on Ctrl so an ordinary move over the grid still costs nothing.

[[crates/scribe-client/src/main.rs#TerminalView#press_opens_link]] sits between the scrollbar and mouse reporting in [[crates/scribe-client/src/main.rs#TerminalView#press_grid]]: a modifier chord on a detected link is aimed at the terminal, not at the program in it. The gate is deliberately narrow — with no link under the pointer the press falls straight through, so Ctrl+click keeps working for programs that use it. A consumed press parks `GridDrag::Link` so the matching release is swallowed rather than handed to a tracking application that never saw the press, and so a drag afterwards paints no selection.

[[crates/scribe-client/src/main.rs#TerminalView#press_opens_link]] keeps the three kinds apart: an OSC 8 URI is program-supplied and goes through the scheme-allowlist gate that can raise the confirmation dialog, a heuristic URL keeps the silent non-allowlisted drop, and a path is not a URI at all. The same detector fills the right-click menu's open rows through [[crates/scribe-client/src/main.rs#TerminalView#open_context_menu]], which used to hand `ContextMenuRequest` a hardcoded `https://example.com/spec` for every cell — so every right-click offered to open it. Those rows now appear only over a cell that carries a link, which is why `overlay-actions.sh` addresses its target row two rows higher than it used to.

### Failed link opens

[[crates/scribe-client/src/link_feedback.rs#classify_open_failure]] maps typed outcomes and target metadata to a safe failure message without reading child stdout or stderr.

Its ordered table names a missing opener first, then `mailto:`, a stat-missing path or `file:` target, a bounded ASCII scheme, an exit code, or a code-less failure. `OpenTarget` carries only the source kind, scheme, and resolved path needed for that decision.

[[crates/scribe-client/src/url_detect.rs#open_url_observed]], [[crates/scribe-client/src/url_detect.rs#open_path_observed]], and [[crates/scribe-client/src/url_detect.rs#open_uri_unguarded_observed]] preserve the spawned child and finally-spawned command beside that target metadata. A missing `code --goto` binary falls through to the platform opener, while a successfully spawned `code` child is final even when it later exits non-zero. The original fire-and-forget functions remain separate for non-Ctrl+click callers.

[[crates/scribe-client/src/url_detect.rs#wait_for_open]] is the bounded worker body for those children. It polls `try_wait` every 100 ms for at most 60 seconds; cancellation or expiry kills and reaps through another bounded `try_wait` loop and returns no report, while a completed child produces an `OpenObservation` for the classifier. No `Child::wait` call exists on this path.

[[crates/scribe-client/src/link_feedback.rs#AnnotationLayout]] owns the cell grammar shared by annotation painters: above the clicked run with a head corner, tail-anchored when that form crosses the right edge, and below only for viewport row zero. It head-truncates with a single ellipsis and suppresses panes below 12 columns or without an adjacent row.

[[crates/scribe-client/src/link_feedback.rs#AnnotationColors#from_theme]] derives the opaque band by an 8% per-channel sRGB mix toward ANSI red, lightens red by ten HSL lightness points while enforcing 4.5:1 text contrast, and gives joinery the same red at 60% alpha.

[[crates/scribe-client/src/terminal_element.rs#TerminalElement#with_annotation]] accepts an optional [[crates/scribe-client/src/terminal_element.rs#AnnotationPaint]] without redoing placement or colour math. A visible paint pass overlays opaque band cells, synthetic-italic message glyphs beside an upright ANSI-red mark, and dimmed box joinery outside the band; it never mutates the `Content` snapshot, so dismissing it repaints the original cells. It also draws a fixed 2px ANSI-red rule for every wrapped failed-link segment, through the same [[crates/scribe-client/src/terminal_element.rs#paint_segment_rule]] raster the hover rule uses — the two share that quad loop and nothing else, so their state, triggering, and dismissal stay separate and each keeps its own colour and thickness. `None` leaves the pass out of idle frames; [[crates/scribe-client/src/main.rs#TerminalView#sync_link_feedback_for_panes]] supplies one paint value per pane only while its annotation is visible.

[[crates/scribe-client/src/main.rs#TerminalView#press_opens_link]] captures the clicked segment, all wrapped run segments, and a [[crates/scribe-client/src/terminal.rs#ContentAnchor]] before calling the observed URL, path, or OSC 8 opener. [[crates/scribe-client/src/main.rs#PendingOpen]] is keyed by pane and carries `{generation, anchor, target, cancel}`; replacing that pane's entry cancels the older bounded worker without disturbing another pane. [[crates/scribe-client/src/main.rs#PendingOsc8Open]] carries either the observed click anchor or a fire-and-forget origin through the disallowed-scheme dialog, so **Open Anyway** preserves Ctrl+click feedback while context-menu activation keeps its old behavior.

[[crates/scribe-client/src/main.rs#TerminalView#finish_link_open]] accepts only the current generation, revalidates the anchor revision, classifies the typed outcome, and traces instead of painting when the pane, session, revision, or annotation geometry is stale. [[crates/scribe-client/src/main.rs#TerminalView#sync_link_feedback_for_panes]] revalidates visible annotations on every pane frame, so any non-empty PTY output to the clicked session (which bumps the content revision) removes only that pane's annotation; a focus or tab change neither clears the state nor paints it over a different session. Its returned [[crates/scribe-client/src/terminal_element.rs#AnnotationPaint]] values feed `with_annotation`, preserving the underlying `Content` cells.

[[crates/scribe-client/src/main.rs#TerminalView#attach_root_interactions]] observes key-down and mouse-down in GPUI's capture phase and wheel events in the ordinary bubble phase, calling [[crates/scribe-client/src/main.rs#TerminalView#dismiss_link_annotations]] without stopping propagation. The triggering input therefore continues to its modal, control, or PTY target. [[crates/scribe-client/src/main.rs#TerminalView#render_status_bar]] appends every currently painted annotation message to the existing `Role::Status` accessibility label; no focus-change handler participates in dismissal.

### Resolving a Path Link

What a relative link in a pane is relative *to*: that pane's shell, never the client process. [[crates/scribe-client/src/url_detect.rs#resolve_path]] is the pure half of [[crates/scribe-client/src/url_detect.rs#open_path]], split out so the rule is unit-tested without spawning anything.

The CWD comes from [[crates/scribe-client/src/main.rs#TerminalView#focused_cwd]] — the server-reported OSC 7 directory on the focused pane, which the server also synthesises from `/proc/<pid>/cwd` when a shell sets only its title. Without one the path is handed over unresolved rather than resolved against a guess: the OS handler failing on a relative path is a visible, correct failure, where silently opening the wrong file is not.

The `./` the detector matched on comes back off, because the string reaches `xdg-open`, `code --goto`, and the log line. `std::path::absolute` does that removal — it drops `.` components and deliberately leaves `..` alone, which is the behaviour wanted here: collapsing `..` lexically names a different file whenever a symlink sits on the path, and the OS resolves it correctly anyway. It is only ever called on an already-absolute path, since on a relative one it would resolve against this process's directory — the one answer the function exists to avoid.

### Hard-Break Continuation

Joining a URL split by a program-side line break, where no `WRAPLINE` flag connects the rows and the logical-line join cannot fire.

Programs that lay out their own text (Claude Code's Ink renderer, pagers, shell line editors) hard-wrap long URLs with an explicit newline instead of letting the terminal soft-wrap, so without this pass the URL is detected truncated at the break.

The URL scanner joins across hard breaks: whenever a heuristic URL match is the last content on its row (only blank filler follows it to the end of the logical line),  fetches the logical line below and consults  — the join policy — with a `HardBreakContext` (the break column vs the grid's last column, the broken row's cells, and the full next line). The policy returns the column where the URL body resumes (cells before it, e.g. a program-drawn gutter indent, stay outside the span) or `None` to refuse. Joins are capped at `MAX_HARD_JOIN_ROWS` explicit breaks; soft-wrapped rows inside a continuation line do not count against the cap. A continuation never absorbs cells covered by an OSC 8 span (FR-004) — the appended run is cut at the first such cell.

The policy is modelled on kitty, the only major terminal that bridges hard breaks by default (its `url_excluded_characters` docs allow newlines "to accommodate programs such as mutt"; mid-row breaks were declined in kitty#2927): a break is bridged only when the URL ran **exactly to the terminal edge** and the next row resumes with URL characters at column 0. iTerm2 offers the same behaviour opt-in (`ignoreHardNewlinesInURLs`, default off); Alacritty, WezTerm, VTE/GNOME Terminal, Windows Terminal, and Konsole all treat a hard end-of-line as an absolute barrier (their search haystacks insert `\n` exactly at non-wrapped row ends), with OSC 8 as the ecosystem's sanctioned producer-side fix. Scribe extends the kitty rule in three guarded directions: a continuation behind a program-drawn gutter (e.g. Claude Code's banner bar `▏`) is accepted when the broken row carries the identical gutter run (); a pure-space table-alignment indent is accepted up to a separate 32-column cap even when the broken row has content at that prefix (); and a next row that starts its own scheme prefix is a new link, never a continuation. The admitted false-positive class — a flush-to-edge URL followed by a column-0 word joins — is exactly kitty's default behaviour; kitty's opt-out precedent (`url_excluded_characters "\n"`) is the model if a config toggle is ever wanted.

Cells consumed as continuation tails are masked from later line scans () so a joined tail such as `articles/15424964` is not re-matched as a fresh bare path on its own row.

### Explicit Hyperlinks

OSC 8 explicit hyperlinks are surfaced as a distinct `SpanKind::Osc8Hyperlink` so the displayed text can be inspected separately from the destination URI. Parsing lives upstream in `alacritty_terminal`'s VTE Perform impl.

[[crates/scribe-client/src/url_detect.rs#scan_osc8_hyperlinks]] tracks the last visible span for each OSC 8 ID and URI pair. Runs on the same or consecutive rows form one hover target even when other links appear between them, as in adjacent table columns. A skipped row or a different destination starts a separate span. Alacritty gives each anonymous open its own ID.

[[crates/scribe-client/src/url_detect.rs#flush_osc8_span]] appends each matching run's `RowSegment` values to the original span without changing the order of first appearance. Hover and click use the combined segments. The heuristic pass excludes each run separately (FR-004), leaving gaps available for URL and path detection (FR-014).

URI length is capped at 2048 bytes (FR-010). Upstream VTE (in the `std` build Scribe uses) does not cap OSC sequence length, so Scribe applies the cap in `scan_osc8_hyperlinks` itself; URIs longer than the cap are treated as absent and the affected cells fall back to the heuristic detector.

### OSC 8 Hover Preview

A bare pointer over an explicit OSC 8 span immediately underlines its label and replaces the status bar's left group with a muted `→` plus the target URI, so the destination is visible before activation.

[[crates/scribe-client/src/main.rs#TerminalView#refresh_osc8_hover]] caches the pane, cell, and published content snapshot, re-resolving a stationary pointer after output, scroll, or resize. [[crates/scribe-client/src/status_bar.rs#truncate_url]] preserves the URI's head and tail within the measured status-bar width, and the accessibility status label retains its full value. The budget comes from [[crates/scribe-client/src/status_bar.rs#measure_left_budget_cols]] after [[crates/scribe-client/src/status_bar.rs#fit_right_group]] has already fitted the right group to the window, and the hover rebuild keeps that fitted right group, so hovering a link never re-grows or re-trims the graphs. Leaving the span or holding a modifier restores the live left group; heuristic URLs and paths retain only the Ctrl-click affordance.

### Disallowed-Scheme Confirmation

Activation of an OSC 8 hyperlink whose scheme is outside the existing outbound allowlist routes through a confirmation dialog instead of opening unprompted or being silently blocked.

 is a sibling of the close and update dialogs that shows the URI (head+tail truncated for long URIs so the tail stays visible) plus a "scheme normally blocked" warning. **Cancel** (default focus, also bound to Esc) dismisses without opening; **Open Anyway** routes the URI through `url_detect::open_uri_unguarded`. Allowed-scheme hyperlinks bypass the dialog entirely so the common-case activation latency is unchanged.

[[crates/scribe-client/src/main.rs#TerminalView#route_osc8_activation_from]] shares [[crates/scribe-client/src/url_detect.rs#is_allowed_osc8_target]] between Ctrl+click and `ContextMenuAction::OpenOsc8Url` activation. Absolute filesystem targets such as `/tmp/preview.png` bypass scheme confirmation because they have no URI scheme. They reach the OS handler verbatim, including spaces and colons in filenames; observed opens retain absolute-path metadata for failure feedback. This does not broaden the URL prefix allowlist or automatically allow other scheme-less targets. Heuristic `ContextMenuAction::OpenUrl` actions retain their existing prefix guard.

Plain clicks are forwarded to the mouse-reporting application rather than handled by Scribe's Ctrl+click router. For manual verification after rebuilding the client, print an OSC 8 link with an absolute image target using `printf '\033]8;;/tmp/preview.png\033\\Mobile preview\033]8;;\033\\\n'`. Ctrl+click and right-click "Open URL" must open the image without a scheme dialog; a `custom://host/preview` target must still prompt. No scan or render work is added; the new path check runs only during activation.

### Tab links

A `scribe://tab/<uuid>` link in any pane, as plain text or an OSC 8 target, opens the tab it names instead of going to the OS opener, so a reference an agent prints is a jump to that tab.

The scanner treats only a whole reference as a link, through [[crates/scribe-common/src/agent.rs#tab_reference_session]], and leaves the OS opener's prefix allowlist unchanged. Ctrl+click and the context menu's Open URL row both reach [[crates/scribe-client/src/main.rs#TerminalView#open_tab_link]] before any OS route or the disallowed-scheme dialog. A tab in this window switches directly. Otherwise a transient `DispatchAction` asks the server for the window holding the session, which may be in a restore-child process (see [[server#Server#Agent API#Actions and input#Focus resolves the session's window]]). A refusal toasts "That tab is no longer open"; an unreachable server toasts that instead.

Ctrl+click is caught by Scribe first and works in Pi like in any pane. A plain click in fullscreen Pi goes to Pi's own link opener, which the Pi adapter routes to the tab (see [[server#Server#Hook Channel#Pi Extension Adapter#Tab reference links]]).

### Clipboard Dialog

OSC 52 read and write requests issued by PTY-side programs surface through an in-app confirmation dialog whose chrome mirrors the disallowed-scheme dialog verbatim (spec 010 / ).

 is a sibling of the disallowed-scheme dialog rendered through the same `DialogLayout` / `DialogRenderer` / `CellInstance` quad pipeline. It is opened by the `ServerMessage::ClipboardPromptRequest` handler on `App` and dismissed when the user chooses an action; the choice is forwarded to the server as `ClientMessage::ClipboardPromptResponse` carrying the matching `PromptId`. Wave 4 surfaces all four buttons in a single row, left to right: **Deny once** (default focus, also bound to Esc), **Always deny**, **Allow once**, **Always allow**. Tab cycles forward across all four; Shift+Tab cycles back. The two `Always*` variants both resolve the single in-flight prompt AND, in a window of this machine's own server, persist the corresponding policy axis to disk ([[crates/scribe-client/src/clipboard.rs#settled_mode]]). In a remote window nothing is written: the answer is about a session on another machine, which keeps it for this device ([[server#Sessions#Clipboard Gating#Always from a remote controller]]), and this machine's `terminal.clipboard.*` is its own policy as a host, which such an answer used to change silently. For a local window:  loads the current `ScribeConfig`, writes `terminal.clipboard.read_mode` or `terminal.clipboard.write_mode` (per the dialog's `op`) to the matching `"allow"` / `"deny"` value, and saves the config back through `scribe_common::config::save_config`. The on-disk change is observed by the server's existing config-file watcher and rebroadcast as `ConfigReloaded`, which lands as a `ClipboardCommand::RefreshPolicy` in every live PTY-reader task; the server-side prompt-response handler also mutates its in-memory policy snapshot immediately so the next OSC 52 op outside the burst window sees the persisted mode without waiting for the file-watcher round-trip.

The body copy varies by op: reads show "A program in this terminal wants to read the clipboard"; writes show the same lead together with a head-and-tail truncated payload preview built server-side per FR-006. Selection target (`clipboard` vs `primary selection`) is mentioned inline so the user can tell `c` from `p` requests apart.

The host clipboard bridge backing the dialog reuses the same `arboard::Clipboard` handle already wired into `App` for user-driven copy / paste (research decision 3 /  and `#App#bridge_write`). The bridge is policy-agnostic — the read / write modes live server-side — and silently fails on `arboard` error per UX-002, collapsing onto a `BridgeError` value the server maps to an empty OSC 52 reply.

Wave 5 wires the selection-target branch and the FR-019 opt-in focus gate. When the incoming `ClipboardSelection` is `Primary` on Linux, the bridge routes through arboard's `GetExtLinux::primary_clipboard` / `SetExtLinux::primary_clipboard` extension traits so X11 reads and writes hit the primary selection rather than the system clipboard; on Wayland the same extension call falls back through arboard's internal mapping, and on macOS / Windows the `#[cfg(target_os = "linux")]`-gated arm is removed so primary collapses onto the regular `get_text` / `set_text` system-clipboard call (spec Assumptions). `bridge_write` additionally consults `self.config.terminal.clipboard_policy.focus_gate_writes` — when the toggle is on and `self.focus.window_focused` is false, the bridge returns `Ok(())` without touching the host clipboard so a background PTY-side program cannot hijack the clipboard while another application holds focus. The toggle defaults off and lives on the client because window-focus state has no synchronous server-side view (research decision 6). The flag is read straight off `App::config`, which the existing config-file watcher refreshes on every save via `handle_config_changed`, so the next OSC 52 write after a settings change already sees the new value without a dedicated IPC variant.

### Copy Hyperlink Address

A right-click on an OSC 8 cell adds a "Copy hyperlink address" entry to the context menu — distinct from "Copy" which copies the displayed text selection unchanged.

The new action variant is `ContextMenuAction::CopyHyperlinkAddress(String)` and the dispatch writes the verbatim URI to the system clipboard via the same path `ContextMenuAction::Copy` uses for text selections. The regular "Copy" path on a selection spanning a hyperlink is unchanged — selecting text inside a hyperlink and copying still yields the displayed text, never the URI.

 gains an `osc8_uri: Option<String>` field that the menu builder uses to decide whether to append the new item and whether the "Open URL" item emits `OpenOsc8Url(uri)` (OSC 8 origin, routes through the allowlist gate) or `OpenUrl(uri)` (heuristic origin, preserves the pre-009 direct-open behaviour).

### Replay-Scrollback Limitation

Hyperlinks reconstructed from `SessionReplay` (zero-downtime hot reattach and cold-restart restore) do **not** carry OSC 8 URIs. *Live* hyperlinks emitted by the PTY after the reattach completes work without regression.

's `snapshot_to_ansi` emits cell characters and SGR style only, with no OSC 8 open/close around hyperlinked runs. Live (post-reattach) hyperlinks ride the normal PTY-output byte path and reach the client-side VTE which populates cells as usual.

Extending `snapshot_to_ansi` to re-emit OSC 8 open/close around hyperlinked runs is the documented follow-up improvement path; it would require a `SessionReplay` byte-format / version bump and is out of scope for the 009-osc8-hyperlinks spec.

## Clipboard Cleanup

When copying from a supported AI coding session,  applies dedent, blockquote normalization, decorative-prefix stripping, then unwrap.

Copy actions decide whether cleanup is active through , which requires both an AI provider — via  (tracker-detected AI state or an AI launch binding on the pane) — and that the pane is **not** on the alternate screen. The provider check keeps cleanup enabled for newly opened Claude Code and Codex tabs before their first hook event arrives; the alternate-screen exclusion disables it for fullscreen TUIs (e.g. Claude Code's fullscreen renderer), whose grid is arbitrary content rather than AI-chat markdown, so a `Shift`-selected copy is taken raw instead of being mangled by the cleanup transforms.

Dedent strips minimum shared leading whitespace. Blockquote normalization removes markdown `>` markers and the rendered `▎` gutter used by some AI UIs so quoted prose copies as plain text. Decorative-prefix stripping removes leading AI status glyphs such as `●` when followed by whitespace. Unwrap then joins hard-wrapped prose at auto-detected wrap width. When no dominant width is detected but at least one line exceeds 40 characters,  joins consecutive non-break lines as a fallback. Structural breaks like bullets, headings, code blocks, and tables are preserved after quote markers and decorative prefixes are removed.

## Window State

Per-window geometry is persisted under the active install flavor's XDG state root via .

Stable installs use `$XDG_STATE_HOME/scribe/windows/{window_id}.toml`, while `scribe-dev` uses `$XDG_STATE_HOME/scribe-dev/windows/{window_id}.toml`. `Kill Window` and a natural exit of the last remaining terminal both remove the file only after the server confirms the window was destroyed.

Additional windows are separate `scribe-client --window-id` processes spawned by . The parent keeps a lightweight wait thread via  so closed child windows do not remain as zombies. Startup timing logs from , , and session-list handling expose whether delays come from config, window/GPU setup, renderer/font atlas setup, IPC, splash gating, or session creation.

All geometry (position and size) is stored and restored in **logical coordinates** so windows scale correctly on HiDPI/Retina displays. `capture_window_geometry` converts physical pixels to logical using `window.scale_factor()`, and `apply_window_geometry` restores via `LogicalSize`/`LogicalPosition`. Position is stored as Optional since Wayland does not expose window positions. Size is always restored via `request_inner_size` — even for maximized windows — so the GPU surface and pane grids have reasonable pre-configure dimensions on Wayland where `inner_size()` can return a tiny default before the compositor responds. The window is created with an initial 1200×800 logical-pixel hint for the same reason. Maximized state is set after size, and restart-time restore treats size-only or monitor-only records as persisted geometry instead of requiring X11 coordinates.

`apply_window_geometry` returns whether the saved geometry was within the safe range and was actually applied; callers that need to reason about the eventual viewport (cold-restart replay) read the applied geom rather than `window.inner_size()` because both `request_inner_size` and `set_maximized(true)` are async on most compositors and may not yet be reflected when the next synchronous step runs.  converts a saved `WindowGeometry` plus the current `scale_factor` into the physical inner size the window will settle on, so PTY grids and `CreateSession` sizes match the eventual rendered viewport instead of the pre-restore startup hint.

`state` records how the window was displayed as a [[crates/scribe-client/src/window_state.rs#WindowState]] — windowed, maximized, minimized, or fullscreen — replacing the `maximized: bool` that could express neither of the last two. A minimized record also carries `restore_state` (what unminimizing returns to) and every non-windowed record carries `restore_rect`, the pre-maximize/pre-fullscreen rect: the window's own bounds are the work area once it is no longer windowed, and GPUI documents `WindowBounds::Maximized`/`Fullscreen` as taking the *restore* size. EWMH 5.7 also makes restoring the pre-fullscreen geometry the window manager's job, which it can only do if handed that rect. Records written before the enum existed carry `maximized = true|false`; [[crates/scribe-client/src/window_state.rs#WindowRegistry#load_saved]] folds the bool into the state on load and never writes it back. The fold cannot live inside [[crates/scribe-client/src/window_state.rs#normalize_legacy_geometry]] because that short-circuits on `titlebar_normalized`, which records from the intervening client already set.

Reading the live state needs the window manager, not GPUI: GPUI exposes no `is_minimized()`, and its X11 `is_maximized()` is `!hidden && maximized_vertical && maximized_horizontal`, so minimizing a maximized window and quitting persisted "windowed" and brought it back unmaximized. [[crates/scribe-client/src/monitor.rs#observed_window_state]] reads EWMH `_NET_WM_STATE` over the same X11 connection the module keeps for RandR, falling back to GPUI's own answer off X11. `_NET_WM_STATE_HIDDEN` is WM-owned — EWMH 5.7 says it "is a function of some other aspect of the window such as minimization" — so it is only ever read, never written.

`_NET_WM_STATE_HIDDEN` is the *only* signal read for minimization; ICCCM `WM_STATE == IconicState` used to be OR'd in beside it as a pre-EWMH fallback and no longer is. ICCCM 4.1.3.1 makes `IconicState` mean only "not currently mapped", which is equally true of a window on another virtual desktop — something `apply_saved_desktop` now arranges on every restore that names one. Reading that as minimization latched: the capture persisted `minimized`, the next restore obediently re-minimized the window, and its capture read `IconicState` again, so a window hidden once for any reason never came back and no restart cleared it. EWMH is specific where ICCCM is not — HIDDEN means the window "would not be visible on the screen if its desktop/viewport were active" — so it is the one of the two that answers the question actually being asked. The cost is that a pre-EWMH window manager publishing no `_NET_WM_STATE` at all loses minimize detection and keeps GPUI's answer, which is the same thing that already happens off X11. Restoring minimization goes the other way: ICCCM's "map me iconified" is the pre-map `WM_HINTS.initial_state`, which GPUI's in-`Window::new` map puts out of reach, so `TerminalView::apply_pending_minimize` issues `Window::minimize_window` (the ICCCM `WM_CHANGE_STATE` message) from the first frame instead, after the saved position. The window therefore flashes visible for one frame on the way down.

`monitor_name` records which monitor the window was on, so a restore that lands elsewhere can be recognised as such. GPUI's X11 display `uuid()` is a hardcoded nil placeholder, so [[crates/scribe-client/src/monitor.rs#persisted_monitor_name]] resolves the identity itself: the RandR connector name (`DP-4`) of the monitor containing the window, falling back to GPUI's display UUID where it is real (a stable v5 hash of the output name on Wayland, the CGDisplay UUID on macOS), then `None`. The nil-UUID placeholder ([[crates/scribe-client/src/window_state.rs#NIL_MONITOR_ID]]) that v0.1.0 cutover clients wrote is not a connector name and can never match one, so the post-move landing check skips it rather than warning on every such start; those records self-heal to `RandR` names on the next capture.

`desktop` records the virtual desktop the window was on, as EWMH `_NET_WM_DESKTOP`, with `0xFFFFFFFF` meaning "all desktops" — without it a window that lived on desktop 3 came back on whichever desktop happened to be current. [[crates/scribe-client/src/monitor.rs#window_desktop]] reads it off the window over the same X11 connection as the rest, and it is `None` off X11 and wherever the window manager publishes no desktop, which is also what a single-desktop window manager looks like. Restoring it is the same shape as the minimize restore: EWMH 5.5 says the window manager "should honor `_NET_WM_DESKTOP` whenever a withdrawn window requests to be mapped", a pre-map property that GPUI's map inside `Window::new` puts out of reach, so [[crates/scribe-client/src/monitor.rs#apply_saved_desktop]] sends the post-map `_NET_WM_DESKTOP` client message to the root instead — the same client-message path the placement move uses, gated on the atom appearing in `_NET_SUPPORTED`. The window therefore appears on the current desktop for one frame before it is sent away. `TerminalView::apply_saved_desktop` issues it after the position move because a window on another desktop is unmapped and stops painting: the move has to be out before the window leaves, and the landing check the restore is waiting on only completes when the user returns to that desktop.

`zoom` records the font zoom level the window was last at, and it is the one restored property that is not geometry: every other window state came back across a quit while a deliberately zoomed grid dropped to the configured size. What is stored is the LEVEL — the signed point delta [[crates/scribe-client/src/zoom.rs#ZoomState]] holds — never the resulting size, so a later `appearance.font_size` edit still rebases the delta through [[crates/scribe-client/src/main.rs#zoomed_font]] instead of being overridden by a size captured against the old base. [[crates/scribe-client/src/main.rs#TerminalView#opening_font]] applies the record's level before the first frame so the window never paints at the configured size on its way to the restored one, and [[crates/scribe-client/src/main.rs#TerminalView#adopt_assigned_geometry]] applies it for a process that only learns which window it is holding from `Welcome` — without that second call the next capture would write level 0 over the adopted window's record. [[crates/scribe-client/src/zoom.rs#ZoomState#at_level]] re-clamps whatever is read back into the `-7..=7` range the live steps saturate at, because the record is a TOML file a user can put any `i8` in. This is a deliberate divergence from the legacy client, which reset zoom on every start; the zoom-reset action remains the escape hatch for a level the user cannot read.

The saved rect itself is reconciled with the live layout by [[crates/scribe-client/src/window_state.rs#clamp_geometry_to_layout]], against the work areas [[crates/scribe-client/src/monitor.rs#connected_monitors]] enumerates. This used to be a gate that dropped `x`/`y` when the record named a monitor that was verifiably gone, which both handed the window back to the window manager's default placement and kept a size the remaining screen could not hold — a 3840-wide window reopening on a 1920-wide screen, with whatever the window manager settled on persisted afterwards. Clamping is what toolkits do instead, and what Zed is missing in zed-industries/zed#12521 and #47231: the window comes back as close to where the user left it as the layout allows, and reachable.

A rect that still touches a work area is clamped into the union of the areas it touches, so a window deliberately spanning two monitors keeps spanning them and only an oversized one is shrunk — that union is also what keeps the v0.1.x upgrade regression (every nil-UUID record losing its position and side-by-side windows re-opening stacked) from returning, since a window already on screen is left exactly where it is. A rect that touches nothing is moved onto the monitor nearest its centre and adopts that monitor's name, so `verify_restored_position` does not report the deliberate move as the window manager picking the wrong screen. An empty monitor list (macOS, pure Wayland, no RandR) means nothing is verifiable and the record is returned untouched.

The clamp target is the **work area**, not the whole monitor: `connected_monitors` intersects each RandR rect with EWMH `_NET_WORKAREA`, so a clamped window clears panels and docks instead of landing under them. `_NET_WORKAREA` is screen-wide rather than per-monitor, which makes the intersection exact for a panel spanning a screen edge (the usual case) and merely conservative for one covering a single monitor; a window manager that publishes no usable rect leaves the full monitor rect in place.

The origin recorded beside it is only stored when the platform reports one. Wayland hides window positions and GPUI answers `(0, 0)` for every window there, so a capture that read the origin straight out of the bounds persisted that fake corner as if the user had put the window in it — and the layout clamp cannot catch it, because off X11 the connected-monitor list is empty and an empty list means "unverifiable, keep the record". [[crates/scribe-client/src/window_state.rs#geometry_from_bounds]] therefore takes an `Option` origin instead of reading it off the bounds, so the decision cannot be silently dropped, and [[crates/scribe-client/src/monitor.rs#window_origin_is_exposed]] makes it: on Linux, holding an X11 window id (X11 is the only Linux backend with an origin, and the handle check is free next to the `RandR` round trips); true everywhere else, since macOS and Windows report a real one. A record captured without an origin restores at the default placement rather than in the screen corner.

### Cold Restart Restore Store

The  persists logical window state for cold restart recovery under `$XDG_STATE_HOME/{flavor}/restore/`.

A debounced save runs after every layout change via `report_workspace_tree`, snapshotting workspace splits, tabs, pane trees, and per-pane launch bindings. Restore directories are hardened to `0700`, and snapshot, index, lock, and temporary files are written as `0600` because launch bindings can include prompt text and provider conversation IDs. The client writes the per-window snapshot file before adding that window ID to the shared restore index, so a failed snapshot write cannot leave a dangling index entry. Empty snapshots with no replayable tabs or launches are not persisted; if an empty server starts with only those stale entries, startup falls back to a fresh session instead of replaying a blank window forever. On startup with an empty `SessionList`, the bootstrap client atomically claims the first replayable entry from the restore index and rebuilds the layout via , then creates sessions for each saved pane. Before replay, the client reapplies geometry from the claimed snapshot's original window ID because a true cold restart connects to a fresh server that has already assigned a new window ID in `Welcome`. The geometry that was actually applied is also threaded into  so the replay sizes pane grids and the initial `CreateSession` from  rather than `window.inner_size()`; without this, maximized windows created PTYs at the 1200×800 startup hint and stayed undersized for the lifetime of the session because the corrective resize from the eventual `WindowEvent::Resized` is dispatched while panes still hold placeholder session IDs that the server cannot match. If more saved windows remain, it spawns fresh `--restore-child` client processes; each child claims exactly one additional entry and never fans out again. The claim path scans the remaining index entries for readable per-window files and drops stale IDs before deciding how many child windows to launch, so partially missing restore files cannot fan out duplicate blank windows. Explicit close or quit clears the snapshot and sets `quit_restore_cleared` so the subsequent server-disconnect event does not re-save it; server crash preserves it. Restore is skipped when the client was launched with `--window-id` (i.e. spawned as a new window by an existing client) to prevent claiming a live window's snapshot.

Claiming is non-destructive ([[crates/scribe-client/src/restore_state.rs#RestoreStore#claim_first_window]]): the claimed id moves to the index's `claimed` list beside a timestamp — not claimable again while the claim is younger than the 15-minute [[crates/scribe-client/src/restore_state.rs#CLAIM_TTL_MS|CLAIM_TTL_MS]], which rate-limits a crash loop to one replay of the same snapshot per TTL while letting a claimant that crashed mid-replay return the layout to service — while the file itself survives as the window's last good layout. It disappears only when a replacement is durably on disk: a fresh snapshot save clears the claim through [[crates/scribe-client/src/restore_state.rs#RestoreStore#upsert_index]], and the claiming window retires the old file after its first successful post-claim flush (or on an explicit quit or close). Non-replayable entries are still pruned at claim time, and so is an index entry whose file is gone; a file that exists but did not load is kept (left in place, or set aside as `.toml.unreadable` for 30 days when it does not parse). A reconnect that finds the server kept its sessions therefore no longer destroys the last good snapshot — the failure mode that lost layouts in the v0.0.23→v0.1.0 update, where one reconnect both flattened the window and deleted the only snapshot of the real layout.

AI panes persist `conversation_id` via hook events that include provider conversation IDs from hook JSON payloads.  preserves an existing non-None `conversation_id` when subsequent state updates omit it, ensuring hooks without conversation access do not erase the tracking ID. When the tool later emits `AiStateCleared`, the pane's launch binding is demoted back to `shell` before the next snapshot so a normal shell tab that temporarily ran an AI CLI does not cold-restart back into `--resume`. On replay, panes with a `conversation_id` launch the provider's targeted resume command (`claude --resume <id>` or `codex resume <id>`); those without fall back to the generic resume picker.

Prompt bar state rides the same [[crates/scribe-client/src/restore_state.rs#LaunchRecord]] rather than a separate store: `LaunchRecord` flattens the pane's [[crates/scribe-common/src/protocol.rs#SessionPromptState]] (`first_prompt`, `latest_prompt`, `latest_prompt_at`, `latest_prompt_finished_at`, `prompt_count`) so each field defaults individually for snapshots written before it existed. [[crates/scribe-client/src/restore_replay.rs#queue_from_launch_record]] carries that state into the replayed [[crates/scribe-client/src/restore_replay.rs#PaneRestore]] via [[crates/scribe-client/src/prompt_bar.rs#PromptBarData]] so the bar appears immediately after a cold restart, with the timer read back as a frozen or still-ticking value depending on whether `latest_prompt_finished_at` was set. The replayed pane's conversation tracking is seeded from the same record: `queue_from_launch_record` reads the launch's `conversation_id` (present only for an `Ai` launch kind) into `PaneRestore::last_conversation_id`, so [[crates/scribe-client/src/main.rs#AiChrome#note_conversation]] sees the resumed provider re-announce the id it was already given rather than reading it as a conversation switch that would retire the just-restored prompt history. Hot-restart reattach against a surviving server does not go through this path — it seeds prompts and the conversation id straight from `SessionList` via [[crates/scribe-client/src/main.rs#AiChrome#seed_from_session_list]] instead.

## Client Diagnostic Logging

At startup the client mirrors diagnostics to `$XDG_STATE_HOME/{flavor}/client.log`, writing a `client logs mirrored to state-dir file` line that names the live path.

A prior bounded file is truncated; an oversized one rotates to `client.log.1` with the server's 8 MiB policy. The existing standard-stream layer remains for E2E capture.

## Config Watching

A file watcher in  monitors the active install flavor's config root.

Stable installs watch `$XDG_CONFIG_HOME/scribe/` on Linux and `~/Library/Application Support/Scribe/` on macOS; `scribe-dev` uses the corresponding flavor-specific directory. The watcher forwards `ConfigChanged` through the event loop proxy for `config.toml`, theme changes, and on macOS the watched root directory itself, because the `notify` FSEvents backend may report only the directory that must be rescanned after a save. On reload the client reapplies the renderer theme when the preset name changes, when the inline `[theme]` values change under `custom`, and while an external theme file is selected so file edits repaint immediately.

### Startup fallback

A `config.toml` that is present but cannot be read or parsed never stops the client, and never starts it on the defaults either. [[crates/scribe-client/src/config.rs#ClientConfig#from_load]] starts it on [[crates/scribe-client/src/config.rs#fail_closed_config]] and keeps the reason.

The defaults are permissive in places and the unreadable file may have tightened exactly those, so each setting the client itself guards a trust boundary with takes its most restrictive value, written out: a risky paste always asks first (`terminal.paste_confirmation`, default off); an OSC 52 write from a pane is dropped while the window is unfocused (`terminal.clipboard.focus_gate_writes`, default off) and both clipboard modes read `deny`; Smart Selection still selects but offers no action, because the default rules open files, URLs and mail links and the user's own rules are unknown; the remote surfaces stay off. Link opening has no setting to tighten. Appearance, keybindings and everything else keep their defaults. The server makes the matching choice for the settings it enforces ([[server#Configuration#Startup fallback]]).

At startup an empty or absent file means defaults; a dangling symlink is unreadable. On a watcher event [[crates/scribe-client/src/config.rs#ConfigRuntime#poll_reload]] reads the text once. An empty, whitespace-only or absent file can be a save in progress, so the window keeps its settings and notifies its local server to start its own second look. After 1.5 seconds without a newer event the window rereads the file even if the watcher stays quiet: a deliberate reset applies defaults, a completed save applies its contents, and a read or parse failure keeps the previous settings or fallback. A newer event supersedes the pending look. The settled reset does not send a duplicate reload.

The window tells the user in two ways. While it is on the fallback the status bar carries the warning mark the server's fallback notice uses, with this window's reason in the tooltip beside the server's when both are active ([[crates/scribe-client/src/status_bar.rs#push_config_fallback_warning]]); the mark goes when a load succeeds. And [[crates/scribe-client/src/config.rs#ConfigRuntime#take_notice]] yields a toast when the window starts on the fallback, each time a live reload is refused (with what is wrong with the file now, and whether the settings kept are the user's or the fallback; a blank or missing file awaiting its second look does not raise a toast), and when a reload brings the user's settings back. Every reason shown is the first line of the error only, since a TOML error quotes the file. A settings window opened meanwhile shows the fallback values, not the defaults, and says in its status line that edits cannot be saved until the file is fixed; what it does when the file is fixed under it is in [[settings#GPUI Settings Window#The window's copy of the config]].

### GPUI Config Port

The GPUI rebuild reproduces the config watcher and runtime-reload semantics against the frozen `scribe-common` config surface, keeping TOML format, flavor config dirs, inline `[theme]`, and removed-key tolerance identical to the winit client.

 watches the active flavor's  and invokes a caller-supplied closure (instead of a winit `EventLoopProxy`) on each relevant modify, create or remove event (`config.toml`, `themes/`, and the macOS FSEvents directory); a backend rescan request also triggers a reload.  bundles the parsed , the resolved  and its derived  (via ), and the parsed .

 swaps in a freshly parsed config and returns a  naming which live surfaces changed — theme, font metrics, opacity, or chrome geometry. Theme, chrome colors, and keybindings are always recomputed so a saved edit reapplies without a restart; the plan lets the caller skip redundant reapply work. Removed appearance keys deserialize inertly because `ScribeConfig` uses serde defaults and models no `deny_unknown_fields`, so the GPUI paint path never observes them.

#### Terminal Window Reload Wiring

The terminal window owns a  for its whole lifetime, which is what actually turns a saved config edit into a repainted window with no restart.

`notify` delivers its callback on its own thread, which must never touch GPUI entities, so the watcher only bumps a  — an atomic generation counter. The GPUI foreground hops back onto the owning thread through a `cx.spawn` task (`drive_config_reloads` in the client binary) that polls the signal every 120 ms and calls `TerminalView::reload_config`. Polling rather than waking per event collapses the delete/create/modify burst a single editor save produces into one idempotent reload, and  guarantees no save is missed between polls because the counter is monotonic.

 returns `None` when nothing is pending and otherwise reloads from disk, handing back the plan. `TerminalView::apply_config_reload` then reapplies each surface the plan flags: a theme change rebuilds the status-bar palette, the grid's terminal colours and the chrome colors, pushes the new  into the titlebar via , and drops any open palette/context-menu overlay so none keeps painting the old colours; a font change rebuilds the  the grid paints with and republishes the derived cell metrics to the server as a `Resize`; a chrome-geometry change recomputes `tab_height + tab_bar_padding` and `status_bar_height`, updates the retained [[crates/scribe-client/src/titlebar.rs#TitlebarView]] when the tab row changed, invalidates measured pane bounds once, and lets the next measured grid frame reflow and republish/resync every changed pane. The theme's palettes come from one derivation, [[crates/scribe-client/src/main.rs#ThemePalettes]], which the constructor and the theme branch both destructure field by field, and the `[terminal]` settings with no plan flag are replaced whole through [[crates/scribe-client/src/main.rs#TerminalSettings#from_config]], the same derivation the view is built with. Keybindings need no flag — they are re-parsed on every reload and `handle_overlay_key` matches each keystroke against  through , so a saved shortcut edit is live on the next key press.

A local window sends `ConfigReloaded` for a successful save or a file that needs a second look; a parse or read error does not clear the server's fallback notice. The client does not guess which server surfaces changed: the server rereads the same file so clipboard policy, the env store and the remote/share listeners follow. The plan's `opacity_changed()` signal is delivered to `TerminalView::apply_opacity_change`, which clamps the new value from , caches it for the render pass, and pushes a fresh  into the titlebar because that view owns its own palette. Nothing is recreated: the window's surface is already transparent, so the `cx.notify()` ending the reload repaints every alpha-aware background in place. See .

A watcher that fails to start (missing config dir, exhausted inotify watches) is logged and left absent: the window still runs, it just does not live-reload, exactly as the legacy client degrades. The client binary also installs a `tracing_subscriber` at startup — without it every `tracing` call in the GPUI client, including the hot-reload confirmation, was silently discarded.

## GPUI Remote And Sharing Port

The GPUI rebuild ports the feature 013/014/015 multi-machine surfaces into the `lib` target as rendering-independent state machines: the connect picker, dial handshake, displaced-client banner, LAN approval dialog, and sharing overlays.

Each is the transport-free core of a winit  module with the `CellInstance` painting dropped in favour of flattened views the GPUI chrome will consume; the frozen IPC protocol is unchanged.

[[crates/scribe-client/src/remote.rs#RemoteConnect]] merges LAN and Tailscale discoveries, prefers compatible LAN routes and keeps incompatible rows visible with update guidance. It shares the [[crates/scribe-client/src/remote.rs#PickerView]] renderer with the [[client#Remote Control#Reconnect State Machine|recovery overlay]]. The picker dismisses on a backdrop click. Recovery requires an explicit action because it can appear while the user is clicking a terminal.

[[crates/scribe-client/src/remote_dial.rs]] holds the `SCRIBE_REMOTE_DIAL` / `SCRIBE_LAN_DIAL` / `SCRIBE_REMOTE_WINDOW` dial-env spawn hooks, split from the env read so the grammar stays testable without mutating process env. It also ported the winit client's plaintext `RemoteHandshake` preamble, removed on 2026-12-19 when the Tailscale dial became the mutual-TLS one.

The connect picker overlay, dial-env grammar, handshake preambles, and displaced banner are live, documented in , alongside the LAN half in .

The displaced-client  (from ) keeps the `Controlled by <device> (<account>)` headline and Enter-only reclaim;  (from ) keeps the Decline-default focus, fingerprint-word body, and name-collision hint. The sharing surfaces are the roster, the transient hint and the grant/deny prompt in `share.rs`.

## Search Overlay

Find-in-scrollback overlay state in , tracking query text, match results, and highlighted match index.

State module plus GPU-rendered overlay. Methods: `open` (clears previous query and results), `close` (resets all state), `push_char`/`pop_char` (edit the query string), `set_results` (replace match list and reset highlight), `next_match`/`prev_match` (cycle through results with wrap-around), `matches` (borrow all results). Match results are `Vec<SearchMatch>` received from the server. All visible matches on the focused pane are highlighted: the current match uses the full accent background with a contrast foreground, while other matches blend the accent into their existing cell background at 40% intensity.
