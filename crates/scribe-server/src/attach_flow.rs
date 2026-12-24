use std::collections::HashSet;
use std::sync::Arc;

use futures_util::future::join_all;
use tokio::sync::{Mutex, Semaphore};
use tracing::{info, warn};

use scribe_common::ids::SessionId;
use scribe_common::protocol::{ServerMessage, TerminalSize};
use scribe_common::screen_replay::{SessionReplay, build_session_replay};

use crate::ipc_server::{
    AttachAuthority, AttachSessionData, LiveSessionRegistry, SharedWriter, TermCommit,
    TerminalGridTarget, drain_image_replay_debt, finish_sink_attach, lock_sinks,
    note_unpaced_resize_apply, refresh_focus_soon, resize_term_while, send_message,
    set_pty_winsize,
};
use crate::session_manager::snapshot_term;

/// How many sessions may be in the attach replay stage at once, process-wide.
///
/// Each in-flight build holds a whole-grid `ScreenSnapshot` plus its ANSI
/// encoding — ~55 MiB at 200x50 with 10k scrollback — and `AttachSessions`
/// arrives from LAN peers, so an unbounded fan-out made transient allocation a
/// function of how many sessions one request named: 32 entries peaked at
/// 1 595 MiB on the runtime the server actually builds. Eight holds that at
/// 436 MiB, and because the encode moved to the blocking pool it still beats
/// the uncapped inline path per entry at any realistic worker count (spec 017
/// baselines, US2-3).
const MAX_CONCURRENT_REPLAY_BUILDS: usize = 8;

/// Admission control for [`MAX_CONCURRENT_REPLAY_BUILDS`]. Process-wide rather
/// than per-request, because the exposure is the sum over every connected
/// client, not one client's batch. Never closed, so `acquire` only ever fails
/// in a build that has torn the runtime down under us.
static REPLAY_BUILD_SLOTS: Semaphore = Semaphore::const_new(MAX_CONCURRENT_REPLAY_BUILDS);

#[derive(Clone, Copy)]
pub struct AttachClientContext<'a> {
    pub writer: &'a SharedWriter,
    /// Feature 015 (T012): add this connection's sink to each session's set
    /// additively (a shared-mode viewer joins) rather than replacing it (the
    /// `SingleController` / legacy takeover re-point).
    pub additive: bool,
    /// What the attach was authorized against, asked again as each session's
    /// sink goes in.
    pub authority: &'a AttachAuthority,
}

pub async fn attach_sessions(
    session_ids: &[SessionId],
    dimensions: &[TerminalSize],
    live_sessions: &LiveSessionRegistry,
    client: AttachClientContext<'_>,
) -> HashSet<SessionId> {
    // A shared attach reports a viewport, never an unconditional PTY resize.
    let dimensions = if client.additive { &[] } else { dimensions };
    let entries = prepare_attach_entries(session_ids, dimensions, live_sessions).await;
    attach_prepared_entries(entries, live_sessions, client).await
}

/// Collapse an `AttachSessions` request to one (session, geometry) pair per
/// distinct id, keeping each id's first occurrence.
///
/// A repeated id must not fan out twice. Both entries would carry the same
/// session's `ClientWriter`, so the second attach re-opens that sink's
/// buffering window while the first is still building its replay — the two
/// `finish_attach` calls then race with different snapshot cursors — and each
/// duplicate pays for another whole-grid snapshot. Left in, replay cost is a
/// function of the request rather than of the session count, which is the
/// amplification the concurrency cap alone cannot bound.
fn distinct_attach_targets(
    session_ids: &[SessionId],
    dimensions: &[TerminalSize],
) -> Vec<(SessionId, Option<TerminalSize>)> {
    let mut seen = HashSet::with_capacity(session_ids.len());
    let mut targets = Vec::with_capacity(session_ids.len());

    for (i, &session_id) in session_ids.iter().enumerate() {
        if seen.insert(session_id) {
            targets.push((session_id, dimensions.get(i).copied()));
        } else {
            warn!(%session_id, "AttachSessions: duplicate session id in one request, ignored");
        }
    }

    targets
}

async fn prepare_attach_entries(
    session_ids: &[SessionId],
    dimensions: &[TerminalSize],
    live_sessions: &LiveSessionRegistry,
) -> Vec<AttachSessionData> {
    let targets = distinct_attach_targets(session_ids, dimensions);
    let mut sessions = live_sessions.write().await;
    let mut entries = Vec::with_capacity(targets.len());

    for (session_id, target_dims) in targets {
        if let Some(session) = sessions.get_mut(&session_id) {
            entries.push(session.prepare_attach_data(session_id, target_dims));
        } else {
            warn!(%session_id, "AttachSessions: session not found");
        }
    }

    entries
}

/// Run the per-session attach replay concurrently, up to
/// [`MAX_CONCURRENT_REPLAY_BUILDS`] at a time.
///
/// Each session's work (pre-snapshot resize, `SessionReplay` build, wire
/// writes, client-writer install) is an independent future, spawned so the
/// sessions in a batch overlap instead of serializing on one task. The
/// CPU-heavy steps (`snapshot_term`, `snapshot_to_ansi`, zstd compression) run
/// on the blocking pool inside [`take_session_replay`], so they neither occupy
/// a runtime worker nor scale their transient memory with the batch size. The
/// shared IPC writer is a `tokio::sync::Mutex`, which naturally serializes the
/// final wire writes without blocking the parallel snapshot work.
async fn attach_prepared_entries(
    entries: Vec<AttachSessionData>,
    live_sessions: &LiveSessionRegistry,
    client: AttachClientContext<'_>,
) -> HashSet<SessionId> {
    let additive = client.additive;
    let mut handles = Vec::with_capacity(entries.len());
    for entry in entries {
        let writer = Arc::clone(client.writer);
        let live_sessions = Arc::clone(live_sessions);
        let authority = client.authority.clone();
        handles.push(tokio::spawn(async move {
            let session_id = entry.session_id;
            attach_one_session(&entry, &writer, &live_sessions, (additive, &authority))
                .await
                .then_some(session_id)
        }));
    }

    let joined = join_all(handles).await;
    let mut attached = HashSet::with_capacity(joined.len());
    for result in joined {
        match result {
            Ok(Some(session_id)) => {
                attached.insert(session_id);
            }
            Ok(None) => {}
            Err(e) => warn!(error = %e, "attach task panicked"),
        }
    }
    attached
}

/// Attach one session, losslessly.
///
/// The sink is installed FIRST, in the buffering state: from that moment every
/// sink-bound frame is held in emission order against the session's commit
/// cursor instead of going to a sink-less no-op send. The replay then snapshots
/// the Term together with the cursor value it reflects, and the flush replays
/// exactly the frames that snapshot is missing. Neither the pre-fix gap (frames
/// emitted between snapshot and install were lost) nor its naive inverse
/// (install first and duplicate everything the snapshot also carries) survives.
///
/// The concurrency slot is taken *before* the sink goes in, not around the
/// build alone: a sink that started buffering and then queued behind the cap
/// would keep accumulating frames it must eventually shed, and a shed backlog
/// costs a full resync replay — the cap would feed the work it exists to bound.
/// Waiting first is free instead, because the snapshot taken after the wait
/// already contains everything emitted during it — with the one exception the
/// exit-gate check below covers.
///
/// The wait is also long enough for the connection to lose the window, or the
/// window the session, after the request was authorized. So the sink goes in
/// through [`AttachAuthority::begin_sink_attach`], which asks again and
/// installs nothing for a connection that may no longer attach.
///
/// Returns whether the session's sink was installed and released. The
/// connection is attached once its handler admits the batch
/// ([`AttachedSinks::admit`](crate::ipc_server::AttachedSinks)).
async fn attach_one_session(
    entry: &AttachSessionData,
    writer: &SharedWriter,
    live_sessions: &LiveSessionRegistry,
    (additive, authority): (bool, &AttachAuthority),
) -> bool {
    let order = Arc::clone(&crate::ipc_server::lock_sinks(&entry.client_writer).replay_order);
    let _order = order.lock().await;
    let Ok(_slot) = REPLAY_BUILD_SLOTS.acquire().await else {
        warn!(session_id = %entry.session_id, "replay build admission closed; attach abandoned");
        return false;
    };
    // The wait above is the one place an attach can sit while its target dies.
    // `finalize_session_exit` claims this gate, then fans `SessionExited` out
    // with a `None` commit — a frame no replay snapshot reproduces — and then
    // drops the registry entry. Attaching afterwards would hand the client a
    // pane it can never retire, so a claimed gate ends the attach instead.
    if entry.exit_gate.is_finalized() {
        info!(session_id = %entry.session_id, "session exited while attach queued; not attaching");
        return false;
    }
    let Some(began) = authority.begin_sink_attach(entry, writer, additive).await else {
        info!(
            session_id = %entry.session_id,
            "connection lost the session while its attach was queued; not attaching"
        );
        return false;
    };
    if began.claim_ended {
        refresh_focus_soon(live_sessions, entry.session_id);
    }
    let snapshot_commit = if resize_for_attach(entry, writer, live_sessions, began.restore).await {
        send_attach_replay(entry, writer).await
    } else {
        None
    };
    let Some(snapshot_commit) = snapshot_commit else {
        info!(
            session_id = %entry.session_id,
            "connection lost the session while its attach was in flight; nothing more was sent"
        );
        return false;
    };
    finish_sink_attach(&entry.client_writer, writer, snapshot_commit, entry.session_id);
    // The text replay this sink just received carries no images, and on a quiet
    // pane the commit path's drain may never run again — so the debt this
    // attach created is paid here rather than at the application's next byte.
    drain_image_replay_debt(
        &entry.client_writer,
        entry.session_id,
        &entry.terminal_images,
        &entry.image_sharing,
    )
    .await;
    info!(session_id = %entry.session_id, "session attached to new client");
    true
}

/// Whether the sink this attach installed is still on the session.
///
/// The gate that installed it holds its locks only for the install. A
/// takeover, a mode change, the owner leaving or a re-home can come right
/// behind it and take the sink out again, and from then on this attach is
/// working for a connection that has lost the session: it must not resize the
/// session to that connection's geometry or send it the screen. Each of those
/// asks here first. Ending a phone's claim does not need to: the gate does it
/// in the step that installs the sink.
fn still_installed(entry: &AttachSessionData, writer: &SharedWriter) -> bool {
    lock_sinks(&entry.client_writer).contains(writer)
}

/// Put the session at the size this attach asked for, before its snapshot.
/// Returns whether the connection still has the session ([`still_installed`]).
///
/// `restore` is the desktop size a phone's own size had replaced, if this
/// attach ended that. The size asked for wins over it. It is applied when the
/// attach named no grid, as a pane repair does, and when the connection lost
/// the session before its size went in: the phone's control has ended either
/// way, and nothing later would take the session off the phone's size. The
/// caller holds the replay order, so the next attach's size comes after it.
///
/// A phone can take control and set its size again while this waits. The size
/// then becomes the one its control will restore, and the connection attaches
/// to the session as the phone has it.
async fn resize_for_attach(
    entry: &AttachSessionData,
    writer: &SharedWriter,
    live_sessions: &LiveSessionRegistry,
    restore: Option<TerminalSize>,
) -> bool {
    let mut attached = true;
    if let Some(size) = entry.target_dims.filter(|size| size.has_grid()) {
        // Asked with the Term held, so a sever that lands while this waits
        // for it leaves the grid and the PTY at the size they had.
        attached = apply_attach_size(entry, size, live_sessions, || still_installed(entry, writer))
            .await
            .is_some();
        if attached {
            return true;
        }
    }
    if let Some(size) = restore {
        apply_attach_size(entry, size, live_sessions, || true).await;
    }
    attached
}

/// Resize the grid and the PTY to `size` if `still` says so with the Term
/// held, and `None` if it does not. A size that a phone's own size defers is
/// recorded for its end and counts as taken care of.
async fn apply_attach_size(
    entry: &AttachSessionData,
    size: TerminalSize,
    live_sessions: &LiveSessionRegistry,
    still: impl FnOnce() -> bool,
) -> Option<()> {
    let session_id = entry.session_id;
    let target = TerminalGridTarget {
        session_id,
        term: Arc::clone(&entry.term),
        images: Arc::clone(&entry.terminal_images),
        client_writer: Arc::clone(&entry.client_writer),
        sharing: Arc::clone(&entry.image_sharing),
    };
    let mut deferred = false;
    let may_resize = || {
        if !still() {
            return false;
        }
        let mut input =
            entry.input_authority.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        deferred = input.defer_desktop_resize(size, std::time::Instant::now());
        !deferred
    };
    let resized = resize_term_while(&target, size, may_resize).await;
    if deferred {
        return Some(());
    }
    resized?;
    if let Err(error) = set_pty_winsize(entry.resize_fd.as_ref(), size) {
        warn!(%session_id, "pre-snapshot TIOCSWINSZ failed: {error}");
    }
    // This apply bypasses the session's pacer, so the pacer has to be
    // told: a size a previous client's drag left armed must not mature
    // over the geometry this client just attached at, and the report
    // this client sends next belongs in the window that starts here.
    note_unpaced_resize_apply(session_id, live_sessions).await;
    Some(())
}

/// Announce, snapshot and send the session's replay; returns the commit
/// cursor value the snapshot was taken at, or `None` when the connection lost
/// the session on the way ([`still_installed`]) and the attach stops.
///
/// A failed replay build reports cursor 0 so the flush replays everything it
/// buffered — the client is better served by live output than by silence.
async fn send_attach_replay(entry: &AttachSessionData, writer: &SharedWriter) -> Option<u64> {
    let session_id = entry.session_id;

    if !still_installed(entry, writer) {
        return None;
    }
    send_message(
        writer,
        &ServerMessage::SessionCreated {
            session_id,
            workspace_id: entry.workspace_id,
            shell_name: entry.shell_name.clone(),
            ai_launch_origin: entry.ai_launch_origin,
            // An attach acknowledgement answers no `CreateSession`.
            create_launch_id: None,
        },
    )
    .await;

    match take_session_replay(&entry.term, &entry.term_commit).await {
        // The build waits for the Term and then runs for tens of
        // milliseconds: long enough to lose the session, and this is the
        // screen itself.
        Ok(_) if !still_installed(entry, writer) => None,
        Ok((replay, snapshot_commit)) => {
            send_message(writer, &ServerMessage::SessionReplay { session_id, replay }).await;
            Some(snapshot_commit)
        }
        Err(error) => {
            warn!(%session_id, "build_session_replay failed: {error}");
            Some(0)
        }
    }
}

/// Produce a `SessionReplay` for a live session — the unified primitive that
/// both hot-reload handoff (server-to-server) and client reattach use.
///
/// Snapshots the Term and zstd-compresses its ANSI replay. The Term is the
/// durable source of truth — a handoff restore has already fed the
/// predecessor's replay into it — so every attach and every server-side grid
/// read sees the same content, and this pipeline never touches the
/// live-session registry.
///
/// Returns the replay together with the commit-cursor value it was taken at,
/// read inside the same `Term` critical section as the snapshot — the single
/// atom that lets a buffering sink tell the frames this replay already contains
/// from the frames it is missing.
///
/// The build itself runs on the blocking pool: the grid copy,
/// the ANSI encode and the zstd pass are tens of milliseconds of pure CPU at
/// realistic geometries, and leaving them on a runtime worker stalled every
/// other session's I/O on that thread for the duration. The `Term` lock is
/// still acquired asynchronously and simply carried into the blocking task, so
/// the lock ordering and the snapshot/commit atomicity are unchanged.
pub async fn take_session_replay(
    term: &Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
    term_commit: &TermCommit,
) -> std::io::Result<(SessionReplay, u64)> {
    let guard = Arc::clone(term).lock_owned().await;
    // Only the owning PTY reader advances the cursor, and it cannot while this
    // guard is held, so this value is exactly what the snapshot below reflects.
    let commit = term_commit.get();

    tokio::task::spawn_blocking(move || {
        let snapshot = snapshot_term(&guard);
        drop(guard);
        build_session_replay(&snapshot).map(|replay| (replay, commit))
    })
    .await
    .map_err(|error| std::io::Error::other(format!("replay build task failed: {error}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream as StdUnixStream;
    use std::sync::Arc;

    use alacritty_terminal::Term;
    use alacritty_terminal::grid::Dimensions;
    use scribe_common::framing::read_message;
    use scribe_common::ids::WorkspaceId;
    use scribe_common::protocol::ServerMessage;
    use scribe_common::screen_replay::decompress_session_replay;
    use scribe_pty::event_listener::{ScribeEventListener, SessionEvent};
    use tokio::sync::{Mutex, mpsc};

    use crate::session_manager::build_term_config;

    struct TestDimensions;

    impl Dimensions for TestDimensions {
        fn total_lines(&self) -> usize {
            1
        }

        fn screen_lines(&self) -> usize {
            1
        }

        fn columns(&self) -> usize {
            1
        }
    }

    fn unix_stream_pair() -> (tokio::net::UnixStream, tokio::net::UnixStream) {
        let (left, right) = StdUnixStream::pair().unwrap();
        left.set_nonblocking(true).unwrap();
        right.set_nonblocking(true).unwrap();
        (
            tokio::net::UnixStream::from_std(left).unwrap(),
            tokio::net::UnixStream::from_std(right).unwrap(),
        )
    }

    fn make_term(session_id: SessionId) -> Term<ScribeEventListener> {
        let (event_tx, _event_rx) = mpsc::unbounded_channel::<SessionEvent>();
        let listener = ScribeEventListener::new(session_id, event_tx);
        Term::new(build_term_config(1), &TestDimensions, listener)
    }

    fn sample_entry(session_id: SessionId, workspace_id: WorkspaceId) -> AttachSessionData {
        AttachSessionData {
            session_id,
            input_authority: Arc::default(),
            workspace_id,
            shell_name: String::from("zsh"),
            ai_launch_origin: Some(true),
            client_writer: Arc::new(std::sync::Mutex::new(
                crate::ipc_server::AttachedSinks::default(),
            )),
            term: Arc::new(Mutex::new(make_term(session_id))),
            term_commit: Arc::new(TermCommit::default()),
            terminal_images: Arc::new(Mutex::new(
                crate::terminal_image_state::PtyTerminalImageState::new(
                    crate::terminal_image_state::TerminalImageProcessPolicy::v1(),
                ),
            )),
            image_sharing: Arc::new(std::sync::Mutex::new(
                crate::terminal_image_sharing::SessionImageSharing::new(false),
            )),
            resize_fd: Arc::new(std::fs::File::open("/dev/null").unwrap().into()),
            target_dims: None,
            exit_gate: Arc::new(crate::session_exit::SessionExitGate::new()),
        }
    }

    #[tokio::test]
    async fn send_attach_replay_emits_session_created_then_session_replay() {
        let workspace_id = WorkspaceId::new();
        let session_id = SessionId::new();
        let entry = sample_entry(session_id, workspace_id);

        let (server, client) = unix_stream_pair();
        let (_server_read, server_write) = tokio::io::split(server);
        let (mut client_read, _client_write) = tokio::io::split(client);
        let writer: SharedWriter = crate::ipc_server::test_shared_writer(server_write);

        // With no sink of this connection on the session the attach has
        // nothing to announce: the connection lost the session on the way.
        assert_eq!(send_attach_replay(&entry, &writer).await, None);
        assert!(crate::ipc_server::lock_sinks(&entry.client_writer).is_empty());

        crate::ipc_server::begin_sink_attach(&entry.client_writer, &writer, false).await;
        assert!(send_attach_replay(&entry, &writer).await.is_some());

        let msg1 = read_message::<ServerMessage, _>(&mut client_read).await.unwrap();
        let ServerMessage::SessionCreated {
            session_id: got_id,
            workspace_id: got_ws,
            shell_name,
            ai_launch_origin,
            create_launch_id,
        } = msg1
        else {
            panic!("expected SessionCreated, got {msg1:?}");
        };
        assert_eq!(ai_launch_origin, Some(true));
        assert_eq!(create_launch_id, None, "an attach acknowledgement answers no create");
        assert_eq!(got_id, session_id);
        assert_eq!(got_ws, workspace_id);
        assert_eq!(shell_name, "zsh");

        let msg2 = read_message::<ServerMessage, _>(&mut client_read).await.unwrap();
        let ServerMessage::SessionReplay { session_id: replay_id, replay } = msg2 else {
            panic!("expected SessionReplay, got {msg2:?}");
        };
        assert_eq!(replay_id, session_id);
        assert!(!replay.replay_zstd.is_empty());
        let ansi = decompress_session_replay(&replay).expect("decompress");
        assert!(!ansi.is_empty(), "replay ANSI bytes must be non-empty");
    }

    #[tokio::test]
    async fn attach_prepared_entries_runs_all_sessions_concurrently() {
        let live_sessions = crate::ipc_server::new_live_session_registry();
        let workspace_a = WorkspaceId::new();
        let workspace_b = WorkspaceId::new();

        let entries = vec![
            sample_entry(SessionId::new(), workspace_a),
            sample_entry(SessionId::new(), workspace_b),
        ];
        let expected_ids: HashSet<SessionId> = entries.iter().map(|e| e.session_id).collect();

        let (server, _client) = unix_stream_pair();
        let (_read, write) = tokio::io::split(server);
        let writer: SharedWriter = crate::ipc_server::test_shared_writer(write);

        let authority = AttachAuthority::sole_controller(&writer);
        let client =
            AttachClientContext { writer: &writer, additive: false, authority: &authority };
        let attached = attach_prepared_entries(entries, &live_sessions, client).await;

        assert_eq!(attached, expected_ids);
    }

    /// A repeated session id in one `AttachSessions` must fan out once. Two
    /// entries would share the session's sink and each pay for a full snapshot,
    /// making replay cost a function of the request rather than the session
    /// count.
    #[test]
    fn duplicate_session_ids_collapse_to_one_attach_target() {
        let first = SessionId::new();
        let second = SessionId::new();
        let big = TerminalSize { cols: 200, rows: 50, cell_width: 0, cell_height: 0 };
        let small = TerminalSize { cols: 80, rows: 24, cell_width: 0, cell_height: 0 };

        let targets =
            distinct_attach_targets(&[first, second, first, first], &[big, small, small, small]);

        assert_eq!(targets, vec![(first, Some(big)), (second, Some(small))]);
    }

    /// The fan-out must not start a ninth replay build while eight are in
    /// flight: each holds a whole-grid snapshot plus its ANSI encoding, and
    /// `AttachSessions` is reachable from LAN peers.
    #[tokio::test]
    async fn replay_builds_queue_behind_the_concurrency_cap() {
        let permits = u32::try_from(MAX_CONCURRENT_REPLAY_BUILDS).unwrap();
        let hogged = REPLAY_BUILD_SLOTS.acquire_many(permits).await.unwrap();

        let live_sessions = crate::ipc_server::new_live_session_registry();
        let session_id = SessionId::new();
        let entries = vec![sample_entry(session_id, WorkspaceId::new())];

        let (server, _client) = unix_stream_pair();
        let (_read, write) = tokio::io::split(server);
        let writer: SharedWriter = crate::ipc_server::test_shared_writer(write);

        let mut fan_out = tokio::spawn(async move {
            let authority = AttachAuthority::sole_controller(&writer);
            let client =
                AttachClientContext { writer: &writer, additive: false, authority: &authority };
            attach_prepared_entries(entries, &live_sessions, client).await
        });

        // Deterministic, not a race: with every slot held the attach cannot
        // reach its snapshot, so this window can only expire.
        let stalled =
            tokio::time::timeout(std::time::Duration::from_millis(150), &mut fan_out).await;
        assert!(stalled.is_err(), "attach ran with no replay slot available");

        drop(hogged);
        let attached = fan_out.await.unwrap();
        assert_eq!(attached, HashSet::from([session_id]));
    }

    /// Queueing behind the cap is the one window in which an attach's target can
    /// exit under it. `SessionExited` fans out with a `None` commit, so no
    /// replay snapshot reproduces it; attaching anyway would install a sink on
    /// a dead session and leave the client a pane it can never retire.
    #[tokio::test]
    async fn attach_skips_a_session_that_exited_while_queued() {
        let live_sessions = crate::ipc_server::new_live_session_registry();
        let entry = sample_entry(SessionId::new(), WorkspaceId::new());
        let client_writer = Arc::clone(&entry.client_writer);
        assert!(entry.exit_gate.claim_exit(), "a fresh entry's gate must start unclaimed");

        let (server, _client) = unix_stream_pair();
        let (_read, write) = tokio::io::split(server);
        let writer: SharedWriter = crate::ipc_server::test_shared_writer(write);

        let authority = AttachAuthority::sole_controller(&writer);
        let client =
            AttachClientContext { writer: &writer, additive: false, authority: &authority };
        let attached = attach_prepared_entries(vec![entry], &live_sessions, client).await;

        assert!(attached.is_empty(), "an exited session must not report as attached");
        assert!(
            crate::ipc_server::lock_sinks(&client_writer).is_empty(),
            "no sink may be installed on a session that already exited"
        );
    }
}
