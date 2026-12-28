//! Integration tests for the hot-reload handoff flow.
//!
//! These tests verify that sessions survive the serialise → restore → activate
//! cycle that occurs during a zero-downtime server upgrade. They use real PTY
//! pairs (via `openpty`) to exercise the full data path without forking child
//! processes or using the IPC socket layer.

use std::os::fd::OwnedFd;
use std::sync::Arc;

use alacritty_terminal::Term;
use alacritty_terminal::grid::Dimensions;
use tokio::sync::RwLock;
use tokio::sync::mpsc;
use vte::ansi::Processor as AnsiProcessor;

use scribe_common::ai_state::{AiProcessState, AiProvider, AiState};
use scribe_common::ids::{SessionId, WindowId, WorkspaceId};
use scribe_common::protocol::{
    LayoutDirection, SessionContext, ShellTool, WorkspaceTransferResult, WorkspaceTreeNode,
};
use scribe_common::screen::{
    CellFlags, CursorStyle, DecPrivateMode, ScreenCell, ScreenColor, ScreenSnapshot,
};
use scribe_common::screen_replay::build_session_replay;
use scribe_pty::event_listener::ScribeEventListener;

use crate::git_ref_watcher::GitRefWatcherControl;
use crate::handoff::{
    HandoffSession, HandoffState, handoff_state_version, handoff_version_accepted,
};
use crate::ipc_server::{self, LiveSessionRegistry};
use crate::session_manager::{SessionManager, build_term_config, snapshot_term};
use crate::workspace_manager::WorkspaceManager;
use crate::workspace_transfer::{new_transfer_gate, restored_transfer_gate};

#[derive(Clone, Copy)]
struct TestDims {
    cols: usize,
    rows: usize,
}

impl Dimensions for TestDims {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// Build a fresh Term, feed it bytes through `AnsiProcessor`, and return it.
fn term_with_bytes(bytes: &[u8], cols: usize, rows: usize) -> Term<ScribeEventListener> {
    let (tx, _rx) = mpsc::unbounded_channel();
    let listener = ScribeEventListener::new(SessionId::new(), tx);
    let config = build_term_config(100);
    let mut term = Term::new(config, &TestDims { cols, rows }, listener);
    let mut processor: AnsiProcessor = AnsiProcessor::new();
    processor.advance(&mut term, bytes);
    term
}

/// Build a single-session `HandoffState` whose payload is a v5 replay built
/// from the given `Term`.
fn make_v5_state(term: &Term<ScribeEventListener>) -> (HandoffState, Vec<OwnedFd>, Vec<OwnedFd>) {
    let snap = snapshot_term(term);
    let replay = build_session_replay(&snap).expect("build_session_replay");

    let pty = nix::pty::openpty(None, None).unwrap();
    let session = HandoffSession {
        child_identity: crate::child_identity::read_child_identity(std::process::id()),
        cols: snap.cols,
        rows: snap.rows,
        session_replay: Some(Arc::new(replay)),
        shell_name: String::from("zsh"),
        ..HandoffSession::minimal(SessionId::new(), WorkspaceId::new())
    };

    let state = HandoffState {
        version: 5,
        sessions: vec![session],
        workspaces: vec![],
        workspace_tree: None,
        windows: vec![],
        ci_windows: vec![],
        transfer_ledger: vec![],
    };

    (state, vec![pty.master], vec![pty.slave])
}

// ── Helpers ─────────────────────────────────────────────────────

/// Create a minimal `ScreenSnapshot` for testing.
fn dummy_snapshot(cols: u16, rows: u16) -> ScreenSnapshot {
    let cell = ScreenCell {
        c: ' ',
        fg: ScreenColor::Named(0),
        bg: ScreenColor::Named(0),
        flags: CellFlags::default(),
    };

    ScreenSnapshot {
        cells: vec![cell; usize::from(cols) * usize::from(rows)],
        cols,
        rows,
        cursor_col: 0,
        cursor_row: 0,
        cursor_style: CursorStyle::Block,
        cursor_visible: false,
        alt_screen: true,
        active_dec_modes: Vec::new(),
        scrollback: Vec::new(),
        scrollback_rows: 0,
    }
}

/// Build a `HandoffState` with `n` sessions, each backed by a real PTY pair.
///
/// Returns `(state, master_fds, slave_fds)`. The **slave fds must be kept
/// alive** in tests that start PTY reader tasks — dropping them causes
/// the reader to see EOF and remove the session from the registry.
fn make_handoff_state(n: usize) -> (HandoffState, Vec<OwnedFd>, Vec<OwnedFd>) {
    let mut masters = Vec::with_capacity(n);
    let mut slaves = Vec::with_capacity(n);
    let mut sessions = Vec::with_capacity(n);

    for _ in 0..n {
        let pty = nix::pty::openpty(None, None).unwrap();
        sessions.push(HandoffSession {
            child_identity: crate::child_identity::read_child_identity(std::process::id()),
            snapshot: Some(dummy_snapshot(80, 24)),
            shell_name: String::from("zsh"),
            context: Some(SessionContext {
                remote: true,
                host: Some(String::from("builder")),
                tmux_session: Some(String::from("editor")),
            }),
            ..HandoffSession::minimal(SessionId::new(), WorkspaceId::new())
        });
        masters.push(pty.master);
        slaves.push(pty.slave);
    }

    let state = HandoffState {
        version: 4,
        sessions,
        workspaces: vec![],
        workspace_tree: None,
        windows: vec![],
        ci_windows: vec![],
        transfer_ledger: vec![],
    };

    (state, masters, slaves)
}

/// Poll until the live registry reaches the expected session count.
/// Panics after 500 ms if the count is never reached.
async fn wait_registry_count(registry: &LiveSessionRegistry, expected: usize) {
    for _ in 0..50 {
        if registry.read().await.len() == expected {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let actual = registry.read().await.len();
    panic!("registry has {actual} sessions, expected {expected} (timed out after 500 ms)");
}

// ── Tests ───────────────────────────────────────────────────────

fn transfer_leaf(workspace_id: WorkspaceId, session_ids: Vec<SessionId>) -> WorkspaceTreeNode {
    let pane_trees = session_ids.iter().map(|_| None).collect();
    WorkspaceTreeNode::Leaf { workspace_id, session_ids, pane_trees, active_tab_index: 0 }
}

// @lat: [[server#Workspace Transfer#Transfer gate and ledger]]
#[tokio::test]
async fn transfer_ledger_retries_survive_handoff_serialization() {
    let gate = new_transfer_gate();
    gate.lock().await.record(77, WorkspaceTransferResult::Transferred);
    let live = ipc_server::new_live_session_registry();
    let workspaces = Arc::new(RwLock::new(WorkspaceManager::new(vec![])));
    let ci = crate::github_ci::GithubCiTrackerHandle::default();

    let (state, _fds) = crate::handoff::serialize_state(&live, &workspaces, &ci, &gate).await;
    let bytes = rmp_serde::to_vec_named(&state).expect("serialize handoff state");
    let decoded: HandoffState = rmp_serde::from_slice(&bytes).expect("deserialize handoff state");
    let restored = restored_transfer_gate(decoded.transfer_ledger);

    assert_eq!(restored.lock().await.recorded(77), Some(WorkspaceTransferResult::Transferred));
}

// @lat: [[server#Workspace Transfer#Strict pre/post snapshots]]
#[tokio::test]
async fn handoff_snapshot_waits_for_the_transfer_gate_and_is_strictly_post_commit() {
    let source = WindowId::new();
    let target = WindowId::new();
    let left = WorkspaceId::new();
    let right = WorkspaceId::new();
    let left_session = SessionId::new();
    let right_session = SessionId::new();
    let mut manager = WorkspaceManager::new(vec![]);
    for (workspace, session) in [(left, left_session), (right, right_session)] {
        manager.add_session(workspace, session, None);
        manager.assign_session_to_window(source, session);
    }
    manager.set_window_tree(
        source,
        WorkspaceTreeNode::Split {
            direction: LayoutDirection::Horizontal,
            ratio: 0.5,
            first: Box::new(transfer_leaf(left, vec![left_session])),
            second: Box::new(transfer_leaf(right, vec![right_session])),
        },
    );
    let workspaces = Arc::new(RwLock::new(manager));
    let live = ipc_server::new_live_session_registry();
    let gate = new_transfer_gate();
    let ci = crate::github_ci::GithubCiTrackerHandle::default();

    // A pre-transfer snapshot is wholly pre-state.
    let (pre, _) = crate::handoff::serialize_state(&live, &workspaces, &ci, &gate).await;
    assert!(pre.windows.iter().any(|window| {
        window.window_id == source
            && window.session_ids == vec![left_session, right_session]
            && matches!(window.workspace_tree, Some(WorkspaceTreeNode::Split { .. }))
    }));

    // Emulate the transaction owning the gate. A concurrent snapshot cannot
    // read between the source-tree and ownership mutations; it remains parked
    // until the transaction releases, then captures only post-state.
    let transfer = gate.lock().await;
    let snapshot = {
        let live = Arc::clone(&live);
        let workspaces = Arc::clone(&workspaces);
        let gate = Arc::clone(&gate);
        let ci = ci.clone();
        tokio::spawn(async move {
            crate::handoff::serialize_state(&live, &workspaces, &ci, &gate).await.0
        })
    };
    tokio::task::yield_now().await;
    assert!(!snapshot.is_finished(), "snapshot must wait behind the transfer gate");
    workspaces
        .write()
        .await
        .transfer_workspace(source, left, target)
        .expect("commit transfer under the gate");
    drop(transfer);

    let post = snapshot.await.expect("snapshot task");
    assert!(post.windows.iter().any(|window| {
        window.window_id == source
            && window.session_ids == vec![right_session]
            && window.workspace_tree == Some(transfer_leaf(right, vec![right_session]))
    }));
    assert!(post.windows.iter().any(|window| {
        window.window_id == target
            && window.session_ids == vec![left_session]
            && window.workspace_tree == Some(transfer_leaf(left, vec![left_session]))
    }));
}

#[tokio::test]
async fn restore_from_handoff_populates_session_manager() {
    let (mut state, masters, _slaves) = make_handoff_state(1);
    state.sessions[0].title = Some(String::from("window"));
    state.sessions[0].icon_title = Some(String::from("icon"));
    let expected_id = state.sessions[0].session_id;

    let sm = SessionManager::restore_from_handoff(&state, masters, 100);

    let pending = sm.pending_session_ids().await;
    assert_eq!(pending.len(), 1, "restored session should be pending");
    assert_eq!(pending[0].0, expected_id);

    let restored = sm.take_session(expected_id).await.unwrap();
    assert_eq!(restored.meta.shell_name, "zsh");
    assert_eq!(restored.meta.title.as_deref(), Some("window"));
    assert_eq!(restored.meta.icon_title.as_deref(), Some("icon"));
    assert_eq!(
        restored.meta.context.as_ref().and_then(|context| context.host.as_deref()),
        Some("builder")
    );
}

#[tokio::test]
async fn activate_moves_sessions_to_live_registry() {
    let (state, masters, _slaves) = make_handoff_state(2);
    let expected_ids: Vec<SessionId> = state.sessions.iter().map(|s| s.session_id).collect();

    let sm = Arc::new(SessionManager::restore_from_handoff(&state, masters, 100));
    let wm = Arc::new(RwLock::new(WorkspaceManager::new(vec![])));
    let registry = ipc_server::new_live_session_registry();

    let shares = ipc_server::new_window_shares();
    let git_ref_watcher = Arc::new(GitRefWatcherControl::new(false));
    ipc_server::activate_pending_sessions(&sm, &wm, &registry, &shares, &git_ref_watcher).await;

    // SessionManager should now be empty.
    assert!(
        sm.pending_session_ids().await.is_empty(),
        "sessions should have been taken from SessionManager"
    );

    // Wait for spawned insert tasks to complete.
    wait_registry_count(&registry, 2).await;

    let live = registry.read().await;
    for id in &expected_ids {
        assert!(live.contains_key(id), "session {id} missing from registry");
    }
}

#[tokio::test]
async fn serialize_live_returns_activated_sessions() {
    let (mut state, masters, _slaves) = make_handoff_state(1);
    state.sessions[0].title = Some(String::from("window"));
    state.sessions[0].icon_title = Some(String::from("icon"));
    state.sessions[0].ai_launch_origin = Some(true);
    let expected_id = state.sessions[0].session_id;

    let sm = Arc::new(SessionManager::restore_from_handoff(&state, masters, 100));
    let wm = Arc::new(RwLock::new(WorkspaceManager::new(vec![])));
    let registry = ipc_server::new_live_session_registry();

    let shares = ipc_server::new_window_shares();
    let git_ref_watcher = Arc::new(GitRefWatcherControl::new(false));
    ipc_server::activate_pending_sessions(&sm, &wm, &registry, &shares, &git_ref_watcher).await;
    wait_registry_count(&registry, 1).await;

    let attach = registry
        .write()
        .await
        .get_mut(&expected_id)
        .unwrap()
        .prepare_attach_data(expected_id, None);
    assert_eq!(attach.ai_launch_origin, Some(true));
    let (sessions, fds) = ipc_server::serialize_live_for_handoff(&registry).await;
    assert_eq!(sessions[0].ai_launch_origin, Some(true));

    assert_eq!(sessions.len(), 1);
    assert_eq!(fds.len(), 1);
    assert_eq!(sessions[0].session_id, expected_id);
    assert!(sessions[0].session_replay.is_some(), "v5 sender must populate session_replay");
    assert!(sessions[0].snapshot.is_none(), "v5 sender must leave legacy snapshot None");
    assert_eq!(sessions[0].shell_name, "zsh");
    assert_eq!(sessions[0].title.as_deref(), Some("window"));
    assert_eq!(sessions[0].icon_title.as_deref(), Some("icon"));
    assert_eq!(
        sessions[0].context.as_ref().and_then(|context| context.host.as_deref()),
        Some("builder")
    );
}

// @lat: [[lat.md/test#Test Harness#Server handoff#Environment identity survives handoff]]
#[tokio::test]
async fn environment_identity_survives_handoff_restore_and_reexport() {
    let (mut state, masters, _slaves) = make_handoff_state(1);
    let expected_window = WindowId::new();
    let expected_envelope = String::from("launch-env-identity");
    state.sessions[0].env_window_id = Some(expected_window);
    state.sessions[0].env_envelope_id = Some(expected_envelope.clone());

    let bytes = rmp_serde::to_vec_named(&state).unwrap();
    let decoded: HandoffState = rmp_serde::from_slice(&bytes).unwrap();
    let sm = Arc::new(SessionManager::restore_from_handoff(&decoded, masters, 100));
    let wm = Arc::new(RwLock::new(WorkspaceManager::new(vec![])));
    let registry = ipc_server::new_live_session_registry();
    let shares = ipc_server::new_window_shares();
    let git_ref_watcher = Arc::new(GitRefWatcherControl::new(false));

    ipc_server::activate_pending_sessions(&sm, &wm, &registry, &shares, &git_ref_watcher).await;
    wait_registry_count(&registry, 1).await;

    let (sessions, _) = ipc_server::serialize_live_for_handoff(&registry).await;
    assert_eq!(sessions[0].env_window_id, Some(expected_window));
    assert_eq!(sessions[0].env_envelope_id.as_deref(), Some(expected_envelope.as_str()));
}

#[tokio::test]
async fn replayless_handoff_session_restores_blank_and_ignores_the_legacy_snapshot() {
    // `make_handoff_state` fills the retired v4 `snapshot` field (alt screen
    // on, cursor hidden) and carries no `session_replay`. No sender of an
    // accepted handoff version produces that, so the receiver must not read
    // the field: the session is kept and its Term starts blank.
    let (state, masters, _slaves) = make_handoff_state(1);
    let session_id = state.sessions[0].session_id;
    assert!(state.sessions[0].snapshot.is_some());
    assert!(state.sessions[0].session_replay.is_none());

    let sm = SessionManager::restore_from_handoff(&state, masters, 100);
    let restored = sm.take_session(session_id).await.expect("a replay-less session is kept");

    // What an attaching client is sent is the Term's own (blank) state.
    let term_commit = ipc_server::TermCommit::default();
    let (replay, _) = crate::attach_flow::take_session_replay(&restored.term, &term_commit)
        .await
        .expect("take_session_replay");
    assert!(!replay.alt_screen, "the legacy snapshot's alt screen must not be applied");
    assert!(replay.cursor_visible, "the legacy snapshot's hidden cursor must not be applied");

    let term = restored.term.lock().await;
    let rows = visible_rows(&term);
    assert!(rows.iter().all(String::is_empty), "the restored Term must be blank: {rows:?}");
}

#[tokio::test]
async fn restore_from_handoff_v5_replay_populates_term_durably() {
    // Source Term with identifiable pre-handoff content.
    let src = term_with_bytes(b"pre-handoff-scrollback\r\nline two\r\n", 80, 24);
    let src_snap = snapshot_term(&src);

    let (state, masters, _slaves) = make_v5_state(&src);
    let session_id = state.sessions[0].session_id;

    let sm = SessionManager::restore_from_handoff(&state, masters, 100);

    // The Term carries the restored state; nothing is parked for first attach.
    let restored = sm.take_session(session_id).await.expect("restored session");

    // Snapshotting the restored Term must reproduce the source's cells.
    let restored_term = restored.term.lock().await;
    let after = snapshot_term(&restored_term);
    assert_eq!(after.cells, src_snap.cells, "visible grid must match source");
    assert_eq!(after.scrollback, src_snap.scrollback, "scrollback must match source");
}

#[tokio::test]
async fn restore_from_handoff_v5_restored_term_survives_multiple_snapshots() {
    // Regression guard against the latent "Term empty after first attach"
    // bug: with v5, the Term is durably populated, so repeated
    // snapshot_term() calls must each produce the same cells.
    let src = term_with_bytes(b"durable content\r\n", 80, 24);
    let src_snap = snapshot_term(&src);

    let (state, masters, _slaves) = make_v5_state(&src);
    let session_id = state.sessions[0].session_id;

    let sm = SessionManager::restore_from_handoff(&state, masters, 100);
    let restored = sm.take_session(session_id).await.expect("restored session");

    let first = {
        let guard = restored.term.lock().await;
        snapshot_term(&guard)
    };
    let second = {
        let guard = restored.term.lock().await;
        snapshot_term(&guard)
    };

    assert_eq!(first.cells, src_snap.cells, "first snapshot must match source");
    assert_eq!(first.cells, second.cells, "second snapshot must match first");
}

#[test]
fn dec_private_modes_round_trip_through_ansi_into_term() {
    // F001: a ScreenSnapshot's DEC private mode flags must survive the
    // snapshot_to_ansi -> feed-into-Term path. The encoder emits DECSET
    // sequences for the enabled flags; the VTE processor must set the
    // corresponding TermMode bits on a fresh Term.
    use alacritty_terminal::term::TermMode;
    use scribe_common::screen_replay::snapshot_to_ansi;

    let mut snapshot = dummy_snapshot(80, 24);
    // dummy_snapshot leaves active_dec_modes empty except alt_screen; enable the
    // three under test and drop alt_screen so we exercise the main screen.
    snapshot.alt_screen = false;
    snapshot.active_dec_modes = vec![
        DecPrivateMode::MouseReportClick, // DECSET 1000 -> MOUSE_REPORT_CLICK
        DecPrivateMode::SgrMouse,         // DECSET 1006 -> SGR_MOUSE
        DecPrivateMode::BracketedPaste,   // DECSET 2004 -> BRACKETED_PASTE
        DecPrivateMode::AppCursor,        // DECCKM (\x1b[?1h) -> APP_CURSOR
        DecPrivateMode::AppKeypad,        // DECPAM (\x1b=)    -> APP_KEYPAD
    ];

    let ansi = snapshot_to_ansi(&snapshot);
    let term = term_with_bytes(&ansi, 80, 24);
    let mode = term.mode();

    assert!(
        mode.contains(TermMode::MOUSE_REPORT_CLICK),
        "restored Term must have MOUSE_REPORT_CLICK set from DECSET 1000"
    );
    assert!(
        mode.contains(TermMode::SGR_MOUSE),
        "restored Term must have SGR_MOUSE set from DECSET 1006"
    );
    assert!(
        mode.contains(TermMode::BRACKETED_PASTE),
        "restored Term must have BRACKETED_PASTE set from DECSET 2004"
    );
    // The two non-CSI escapes (DECCKM `\x1b[?1h`, DECPAM `\x1b=`) are verified
    // via Term mode bits rather than a short raw-byte scan, since `\x1b=` has
    // no disambiguating prefix and is collision-prone in a byte search.
    assert!(
        mode.contains(TermMode::APP_CURSOR),
        "restored Term must have APP_CURSOR set from DECCKM"
    );
    assert!(
        mode.contains(TermMode::APP_KEYPAD),
        "restored Term must have APP_KEYPAD set from DECPAM"
    );

    // Cross-check via snapshot_term: re-snapshotting the restored Term must
    // report the same flags, proving the full snapshot -> ANSI -> Term ->
    // snapshot round-trip preserves DEC private modes.
    let restored_snap = snapshot_term(&term);
    assert!(
        restored_snap.active_dec_modes.contains(&DecPrivateMode::MouseReportClick),
        "round-trip lost mouse_report_click"
    );
    assert!(
        restored_snap.active_dec_modes.contains(&DecPrivateMode::SgrMouse),
        "round-trip lost sgr_mouse"
    );
    assert!(
        restored_snap.active_dec_modes.contains(&DecPrivateMode::BracketedPaste),
        "round-trip lost bracketed_paste"
    );
    assert!(
        restored_snap.active_dec_modes.contains(&DecPrivateMode::AppCursor),
        "round-trip lost app_cursor"
    );
    assert!(
        restored_snap.active_dec_modes.contains(&DecPrivateMode::AppKeypad),
        "round-trip lost app_keypad"
    );
}

// ── Spec 017 US7-2: child-identity wire compatibility ───────────────

/// `HandoffSession` as it was shaped before the US7-2 child-identity field —
/// what an N-1 sender puts on the wire. Named `MessagePack` encoding means the
/// only difference that matters is the missing key.
#[derive(serde::Serialize, serde::Deserialize)]
struct PriorHandoffSession {
    session_id: SessionId,
    workspace_id: WorkspaceId,
    child_pid: u32,
    cols: u16,
    rows: u16,
    cell_width: u16,
    cell_height: u16,
    snapshot: Option<ScreenSnapshot>,
    session_replay: Option<scribe_common::screen_replay::SessionReplay>,
    title: Option<String>,
    shell_name: String,
    task_label: Option<String>,
    codex_task_label: Option<String>,
    cwd: Option<std::path::PathBuf>,
    context: Option<SessionContext>,
    ai_state: Option<scribe_common::ai_state::AiProcessState>,
    ai_provider_hint: Option<scribe_common::ai_state::AiProvider>,
}

#[derive(serde::Serialize)]
struct PriorHandoffState {
    version: u32,
    sessions: Vec<PriorHandoffSession>,
    workspaces: Vec<crate::handoff::HandoffWorkspace>,
    workspace_tree: Option<scribe_common::protocol::WorkspaceTreeNode>,
    windows: Vec<crate::handoff::HandoffWindowState>,
}

fn prior_session(child_pid: u32) -> PriorHandoffSession {
    PriorHandoffSession {
        session_id: SessionId::new(),
        workspace_id: WorkspaceId::new(),
        child_pid,
        cols: 80,
        rows: 24,
        cell_width: 8,
        cell_height: 16,
        snapshot: None,
        session_replay: None,
        title: Some(String::from("editor")),
        shell_name: String::from("zsh"),
        task_label: None,
        codex_task_label: None,
        cwd: Some(std::path::PathBuf::from("/tmp")),
        context: None,
        ai_state: None,
        ai_provider_hint: None,
    }
}

/// An N-1 payload carries no identity, so the receiver must decode it and
/// treat the child as unproven rather than reject the handoff.
#[test]
fn prior_version_payload_decodes_with_absent_child_identity() {
    let state = PriorHandoffState {
        version: 5,
        sessions: vec![prior_session(4242)],
        workspaces: vec![],
        workspace_tree: None,
        windows: vec![],
    };

    let bytes = rmp_serde::to_vec_named(&state).unwrap();
    let decoded: HandoffState = rmp_serde::from_slice(&bytes).unwrap();

    assert_eq!(decoded.version, 5);
    assert!(decoded.ci_windows.is_empty(), "older handoff defaults to no active CI windows");
    let session = decoded.sessions.first().expect("one session");
    assert_eq!(session.child_identity, None, "absent field must default to None");
    assert_eq!(session.env_window_id, None, "absent field must default to None");
    assert_eq!(session.env_envelope_id, None, "absent field must default to None");
    assert_eq!(session.shell_tool, None, "absent field must default to None");
    assert_eq!(session.child_pid, 4242);
    assert_eq!(session.title.as_deref(), Some("editor"));
    assert_eq!(session.icon_title, None, "absent field must default to None");
    assert_eq!(session.shell_name, "zsh");
    assert_eq!(session.cell_width, 8);
    assert_eq!(session.cwd.as_deref(), Some(std::path::Path::new("/tmp")));
    assert_eq!(session.cwd_reported, None);
}

#[tokio::test]
async fn handoff_restores_cwd_authority_from_current_and_prior_senders() {
    for reported in [None, Some(false), Some(true)] {
        let (mut state, masters, _slaves) = make_handoff_state(1);
        let session = &mut state.sessions[0];
        session.cwd = Some("/work/nested".into());
        session.cwd_reported = reported;
        let id = session.session_id;
        let bytes = rmp_serde::to_vec_named(&state).unwrap();
        let decoded: HandoffState = rmp_serde::from_slice(&bytes).unwrap();
        let manager = SessionManager::restore_from_handoff(&decoded, masters, 100);
        let restored = manager.take_session(id).await.unwrap();
        assert_eq!(restored.meta.cwd.as_deref(), Some(std::path::Path::new("/work/nested")));
        let restored_as_reported =
            restored.meta.cwd_source == crate::session_meta::CwdSource::RestoredReport;
        assert_eq!(restored_as_reported, reported.unwrap_or(true));
    }
}

/// A current-version payload round-trips the identity so the successor can
/// prove the PID before hanging the child up.
#[test]
fn current_version_payload_round_trips_child_identity() {
    let (mut state, _masters, _slaves) = make_handoff_state(1);
    state.version = 6;
    let recorded = crate::child_identity::read_child_identity(std::process::id());
    state.sessions.first_mut().expect("one session").child_identity = recorded;
    state.sessions.first_mut().expect("one session").icon_title = Some(String::from("icon"));

    let bytes = rmp_serde::to_vec_named(&state).unwrap();
    let decoded: HandoffState = rmp_serde::from_slice(&bytes).unwrap();

    assert_eq!(decoded.sessions.first().expect("one session").child_identity, recorded);
    assert_eq!(decoded.sessions.first().expect("one session").icon_title.as_deref(), Some("icon"));
}

#[tokio::test]
async fn handoff_ai_launch_origin_round_trips_and_restores_independently_of_hints() {
    for origin in [None, Some(false), Some(true)] {
        let (mut state, masters, _slaves) = make_handoff_state(1);
        let session = state.sessions.first_mut().unwrap();
        session.ai_launch_origin = origin;
        session.ai_provider_hint = Some(AiProvider::Pi);
        let session_id = session.session_id;
        let bytes = rmp_serde::to_vec_named(&state).unwrap();
        let restored: HandoffState = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(restored.sessions[0].ai_launch_origin, origin);
        let manager = SessionManager::restore_from_handoff(&restored, masters, 100);
        assert_eq!(manager.take_session(session_id).await.unwrap().meta.ai_launch_origin, origin);
    }
}

#[test]
fn handoff_ai_launch_origin_named_maps_preserve_optional_image_state() {
    use crate::terminal_image_state::{PtyTerminalImageState, TerminalImageProcessPolicy};
    let images = PtyTerminalImageState::new(TerminalImageProcessPolicy::v1())
        .export_handoff(&mut |_| None)
        .state;
    let (mut state, _masters, _slaves) = make_handoff_state(1);
    for (origin, image_state) in [None, Some(false), Some(true)]
        .into_iter()
        .flat_map(|origin| [None, Some(images.clone())].map(|images| (origin, images)))
    {
        state.sessions[0].ai_launch_origin = origin;
        state.sessions[0].image_state = image_state;
        let bytes = rmp_serde::to_vec_named(&state).unwrap();
        let restored: HandoffState = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(restored.sessions[0].ai_launch_origin, origin);
        assert_eq!(
            restored.sessions[0].image_state.is_some(),
            state.sessions[0].image_state.is_some()
        );
    }
}

#[test]
fn handoff_ai_launch_origin_accepts_prior_named_and_positional_fields() {
    struct PriorPositional<'a>(&'a HandoffSession, bool);
    impl serde::Serialize for PriorPositional<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeTuple;
            let mut tuple = serializer.serialize_tuple(if self.1 { 24 } else { 23 })?;
            macro_rules! fields {
                ($($field:ident),+ $(,)?) => { $(tuple.serialize_element(&self.0.$field)?;)+ };
            }
            fields!(
                session_id,
                workspace_id,
                child_pid,
                child_identity,
                cols,
                rows,
                cell_width,
                cell_height,
                snapshot,
                session_replay,
                title,
                icon_title,
                shell_name,
                task_label,
                codex_task_label,
                cwd,
                context,
                ai_state,
                ai_provider_hint,
                shell_tool,
                prompt_state,
                env_window_id,
                env_envelope_id
            );
            if self.1 {
                tuple.serialize_element(&self.0.image_state)?;
            }
            tuple.end()
        }
    }
    let prior = prior_session(4242);
    let decoded: HandoffSession =
        rmp_serde::from_slice(&rmp_serde::to_vec_named(&prior).unwrap()).unwrap();
    assert_eq!(decoded.ai_launch_origin, None);
    // Current pre-origin positional layout, including its optional image slot.
    for image_slot in [false, true] {
        let bytes = rmp_serde::to_vec(&PriorPositional(&decoded, image_slot)).unwrap();
        let positional: HandoffSession = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(positional.ai_launch_origin, None);
        assert_eq!(positional.child_pid, 4242);
    }
}

// @lat: [[test#Test Harness#Pi Provider Compatibility#Remote and handoff version gates]]
#[test]
fn pi_provider_state_requires_v8_and_preserves_safe_handoff_directions() {
    let (mut state, _masters, _slaves) = make_handoff_state(1);
    let session = state.sessions.first_mut().expect("one session");
    session.ai_state = Some(AiProcessState::new_with_provider(AiProvider::Pi, AiState::Processing));
    session.ai_provider_hint = Some(AiProvider::Pi);

    let version = handoff_state_version(&state.sessions);
    assert_eq!(version, 8);
    assert!(handoff_version_accepted(6, 8), "new receiver accepts image-free old sender");
    assert!(handoff_version_accepted(7, 8), "new receiver accepts image-capable old sender");
    assert!(handoff_version_accepted(8, 8));
    assert!(!handoff_version_accepted(8, 7), "old receiver refuses unknown Pi enum safely");
    assert!(!handoff_version_accepted(8, 6), "older receiver refuses unknown Pi enum safely");

    state.version = version;
    let bytes = rmp_serde::to_vec_named(&state).expect("serialize Pi handoff");
    let decoded: HandoffState = rmp_serde::from_slice(&bytes).expect("deserialize Pi handoff");
    assert_eq!(
        decoded.sessions.first().and_then(|restored| restored.ai_provider_hint),
        Some(AiProvider::Pi)
    );
}

// @lat: [[test#Visual E2E Tests#Tab and window chords reach their actions#Typed Pi restore regressions]]
#[test]
fn current_version_payload_round_trips_shell_tool() {
    let (mut state, _masters, _slaves) = make_handoff_state(1);
    state.sessions.first_mut().expect("one session").shell_tool = Some(ShellTool::Pi);

    let bytes = rmp_serde::to_vec_named(&state).unwrap();
    let decoded: HandoffState = rmp_serde::from_slice(&bytes).unwrap();

    assert_eq!(decoded.sessions.first().expect("one session").shell_tool, Some(ShellTool::Pi));
}

// @lat: [[test#Test Harness#Program Resume#A handoff keeps the token and the command]]
/// The Program Resume state is one more named key. A sender that predates it
/// hands over a pane with no token, an older receiver ignores the key, and
/// between two current servers the token and the command both arrive.
#[test]
fn program_resume_state_is_additive_on_the_handoff_wire() {
    use crate::program_resume::ProgramResumeState;
    use scribe_common::protocol::ResumeProgram;

    let prior = rmp_serde::to_vec_named(&prior_session(4242)).unwrap();
    let from_prior: HandoffSession = rmp_serde::from_slice(&prior).unwrap();
    assert_eq!(from_prior.program_resume.token(), None);
    assert_eq!(from_prior.program_resume.current(), None);

    let program = ResumeProgram {
        argv: ["pi", "--session", "0199-abc"].map(String::from).to_vec(),
        cwd: Some(std::path::PathBuf::from("/tmp")),
    };
    let (mut state, _masters, _slaves) = make_handoff_state(1);
    state.sessions.first_mut().expect("one session").program_resume =
        ProgramResumeState::new(Some(String::from("token-of-the-pane")), Some(program.clone()));

    let bytes = rmp_serde::to_vec_named(&state).unwrap();
    let decoded: HandoffState = rmp_serde::from_slice(&bytes).unwrap();
    let restored = &decoded.sessions.first().expect("one session").program_resume;
    assert_eq!(restored.token(), Some("token-of-the-pane"));
    assert_eq!(restored.current(), Some(&program));

    let session_bytes = rmp_serde::to_vec_named(&state.sessions).unwrap();
    let older: Vec<PriorHandoffSession> = rmp_serde::from_slice(&session_bytes).unwrap();
    assert_eq!(older.first().expect("one session").shell_name, "zsh");
    // Adding the key asks for no newer handoff version.
    assert_eq!(handoff_state_version(&state.sessions), handoff_state_version(&[]));
}

/// The reverse direction of the same upgrade rehearsal: an N-1 receiver must
/// ignore the key it has never heard of instead of failing the decode.
#[test]
fn prior_version_receiver_ignores_child_identity_key() {
    let (mut state, _masters, _slaves) = make_handoff_state(1);
    state.sessions.first_mut().expect("one session").child_identity = Some(987_654);

    let bytes = rmp_serde::to_vec_named(&state.sessions).unwrap();
    let decoded: Vec<PriorHandoffSession> = rmp_serde::from_slice(&bytes).unwrap();

    assert_eq!(decoded.first().expect("one session").shell_name, "zsh");
}

/// Read a Term's visible grid as one string per row (trailing blanks trimmed).
fn visible_rows(term: &Term<ScribeEventListener>) -> Vec<String> {
    let snapshot = snapshot_term(term);
    let cols = usize::from(snapshot.cols);
    snapshot
        .cells
        .chunks(cols)
        .map(|row| row.iter().map(|cell| cell.c).collect::<String>().trim_end().to_owned())
        .collect()
}

// @lat: [[server#Server#Crash Recovery Dump#Recovered scrollback seeds a fresh Term]]
#[tokio::test]
async fn recovered_replay_seeds_a_fresh_term_with_the_dead_sessions_content() {
    let source = term_with_bytes(b"old history line\r\nsecond line", 40, 10);
    let replay = build_session_replay(&snapshot_term(&source)).expect("build replay");

    let (tx, _rx) = mpsc::unbounded_channel();
    let listener = ScribeEventListener::new(SessionId::new(), tx);
    let fresh = Term::new(build_term_config(100), &TestDims { cols: 40, rows: 10 }, listener);
    let term = Arc::new(tokio::sync::Mutex::new(fresh));
    let mut processor: AnsiProcessor = AnsiProcessor::new();

    let seeded = ipc_server::inject_recovered_replay(&term, &mut processor, &replay).await;
    assert!(seeded, "a decodable replay must seed");

    let term = term.lock().await;
    let rows = visible_rows(&term);
    assert!(
        rows.iter().any(|row| row.contains("old history line")),
        "recovered content must be on the fresh grid: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("scrollback restored")),
        "the marker line must separate history from new output: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("second line")),
        "the epilogue must not paint over restored content: {rows:?}"
    );
    // The marker line must come after the recovered content, where the fresh
    // shell's first prompt will follow it.
    let content_row = rows.iter().position(|row| row.contains("second line"));
    let marker_row = rows.iter().position(|row| row.contains("scrollback restored"));
    assert!(marker_row > content_row, "marker must trail the content: {rows:?}");
}

// @lat: [[server#Server#Crash Recovery Dump#Recovered scrollback seeds a fresh Term]]
#[tokio::test]
async fn recovered_replay_epilogue_cleans_up_the_dead_sessions_modes() {
    use alacritty_terminal::term::TermMode;

    // The dead session died inside a full-screen app: alt screen, hidden
    // cursor, mouse reporting on. None of that may leak into the fresh shell.
    let source = term_with_bytes(b"\x1b[?1049h\x1b[?25l\x1b[?1000h\x1b[?1006happ frame", 40, 10);
    let replay = build_session_replay(&snapshot_term(&source)).expect("build replay");

    let (tx, _rx) = mpsc::unbounded_channel();
    let listener = ScribeEventListener::new(SessionId::new(), tx);
    let fresh = Term::new(build_term_config(100), &TestDims { cols: 40, rows: 10 }, listener);
    let term = Arc::new(tokio::sync::Mutex::new(fresh));
    let mut processor: AnsiProcessor = AnsiProcessor::new();

    assert!(ipc_server::inject_recovered_replay(&term, &mut processor, &replay).await);

    let term = term.lock().await;
    let mode = term.mode();
    assert!(!mode.contains(TermMode::ALT_SCREEN), "epilogue must exit the alt screen");
    assert!(mode.contains(TermMode::SHOW_CURSOR), "epilogue must re-show the cursor");
    assert!(!mode.contains(TermMode::MOUSE_REPORT_CLICK), "mouse reporting must be off");
    assert!(!mode.contains(TermMode::SGR_MOUSE), "SGR mouse encoding must be off");
    assert!(!mode.contains(TermMode::FOCUS_IN_OUT), "focus events must be off");
}

// @lat: [[server#Server#Crash Recovery Dump#Recovered scrollback seeds a fresh Term]]
#[tokio::test]
async fn undecodable_recovered_replay_leaves_the_session_blank() {
    let source = term_with_bytes(b"content", 40, 10);
    let mut replay = build_session_replay(&snapshot_term(&source)).expect("build replay");
    replay.replay_zstd = vec![0xde, 0xad, 0xbe, 0xef];

    let (tx, _rx) = mpsc::unbounded_channel();
    let listener = ScribeEventListener::new(SessionId::new(), tx);
    let fresh = Term::new(build_term_config(100), &TestDims { cols: 40, rows: 10 }, listener);
    let term = Arc::new(tokio::sync::Mutex::new(fresh));
    let mut processor: AnsiProcessor = AnsiProcessor::new();

    assert!(
        !ipc_server::inject_recovered_replay(&term, &mut processor, &replay).await,
        "a corrupt frame must not seed (and must not feed a partial stream)"
    );
    let term = term.lock().await;
    let rows = visible_rows(&term);
    assert!(rows.iter().all(String::is_empty), "the fresh Term must stay blank: {rows:?}");
}

// ── Reader pause across the handoff snapshot ────────────────────

/// Sender bounds generous enough that only a real hang reaches them.
const TEST_TIMEOUTS: crate::handoff::HandoffTimeouts = crate::handoff::HandoffTimeouts {
    reader_pause: std::time::Duration::from_secs(5),
    request: std::time::Duration::from_secs(5),
    send: std::time::Duration::from_secs(5),
    ack: std::time::Duration::from_secs(5),
};

/// One activated session with a live PTY reader, plus the slave end a child
/// would write its output to.
struct LiveReaderFixture {
    registry: LiveSessionRegistry,
    workspaces: Arc<RwLock<WorkspaceManager>>,
    attach: ipc_server::AttachSessionData,
    slave: OwnedFd,
    _session_manager: Arc<SessionManager>,
}

impl LiveReaderFixture {
    async fn start() -> Self {
        let workspaces = Arc::new(RwLock::new(WorkspaceManager::new(vec![])));
        let registry = ipc_server::new_live_session_registry();
        Self::start_in(registry, workspaces).await
    }

    /// Start one more live session in an existing server's registry, as a
    /// `CreateSession` from a still-connected client would.
    async fn start_in(
        registry: LiveSessionRegistry,
        workspaces: Arc<RwLock<WorkspaceManager>>,
    ) -> Self {
        let (state, masters, mut slaves) = make_handoff_state(1);
        let session_id = state.sessions[0].session_id;
        let session_manager = Arc::new(SessionManager::restore_from_handoff(&state, masters, 100));
        let shares = ipc_server::new_window_shares();
        let git_ref_watcher = Arc::new(GitRefWatcherControl::new(false));
        let before = registry.read().await.len();
        ipc_server::activate_pending_sessions(
            &session_manager,
            &workspaces,
            &registry,
            &shares,
            &git_ref_watcher,
        )
        .await;
        wait_registry_count(&registry, before + 1).await;
        let attach = registry
            .write()
            .await
            .get_mut(&session_id)
            .unwrap()
            .prepare_attach_data(session_id, None);
        Self {
            registry,
            workspaces,
            attach,
            slave: slaves.remove(0),
            _session_manager: session_manager,
        }
    }

    /// Write `bytes` as the child would. No newlines, so the line discipline
    /// passes them through byte for byte.
    fn child_writes(&self, bytes: &[u8]) {
        assert_eq!(nix::unistd::write(&self.slave, bytes).unwrap(), bytes.len());
    }

    /// Write `bytes` as the child would, from a thread of its own, for more
    /// than a PTY is sure to hold.
    ///
    /// A write to the slave blocks once the PTY is full, and how much that is
    /// differs by platform: Linux takes several kilobytes, macOS about one.
    /// The reader runs on the test's own thread, so [`Self::child_writes`]
    /// with that much would wait for a reader that cannot run.
    fn child_writes_in_background(&self, bytes: Vec<u8>) -> std::thread::JoinHandle<()> {
        let slave = self.slave.try_clone().unwrap();
        std::thread::spawn(move || {
            let mut rest = bytes.as_slice();
            while !rest.is_empty() {
                let written = nix::unistd::write(&slave, rest).unwrap();
                rest = &rest[written..];
            }
        })
    }

    /// Bytes the Term has consumed so far.
    async fn commit(&self) -> u64 {
        let _term = self.attach.term.lock().await;
        self.attach.term_commit.get()
    }

    /// Take `expected` bytes of child output off the master, as the
    /// successor's reader would after an upgrade.
    ///
    /// This fd shares its open file description with the reader's, which is
    /// non-blocking, so an empty PTY answers `EAGAIN` instead of hanging the
    /// test.
    async fn read_as_successor(&self, expected: usize) -> Vec<u8> {
        let mut taken = Vec::new();
        let mut buf = [0u8; 64];
        for _ in 0..200 {
            match nix::unistd::read(&*self.attach.resize_fd, &mut buf) {
                Ok(n) => taken.extend_from_slice(&buf[..n]),
                Err(nix::errno::Errno::EAGAIN) => {}
                Err(e) => panic!("reading the PTY master failed: {e}"),
            }
            if taken.len() >= expected {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        taken
    }

    async fn wait_for_commit(&self, expected: u64) {
        for _ in 0..200 {
            if self.commit().await == expected {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("Term commit is {}, expected {expected}", self.commit().await);
    }

    async fn wait_until(&self, what: &str, condition: impl Fn(&Self) -> bool) {
        for _ in 0..200 {
            if condition(self) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("timed out waiting until {what}");
    }

    /// Long enough for a reader that is NOT parked to have consumed anything
    /// the child wrote.
    async fn let_a_live_reader_run() {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    fn sources<'a>(
        &'a self,
        ci: &'a crate::github_ci::GithubCiTrackerHandle,
        transfers: &'a crate::workspace_transfer::TransferGate,
    ) -> crate::handoff::HandoffSources<'a> {
        self.sources_with(ci, transfers, TEST_TIMEOUTS)
    }

    fn sources_with<'a>(
        &'a self,
        ci: &'a crate::github_ci::GithubCiTrackerHandle,
        transfers: &'a crate::workspace_transfer::TransferGate,
        timeouts: crate::handoff::HandoffTimeouts,
    ) -> crate::handoff::HandoffSources<'a> {
        crate::handoff::HandoffSources {
            live_sessions: &self.registry,
            workspace_manager: &self.workspaces,
            github_ci_tracker: ci,
            workspace_transfers: transfers,
            timeouts,
        }
    }
}

/// What a stand-in receiver does once it holds the whole payload.
enum PeerReply {
    Ack,
    HangUp,
    /// Stop after the rename, before the ACK. The sender must restore the
    /// socket without waiting for this receiver to run again.
    SilentThenLate(std::sync::mpsc::Receiver<()>, std::path::PathBuf),
    /// Acknowledge before reading anything and say so on the channel, so the
    /// ACK is already queued when the sender starts. Then take the payload.
    AckFirst(std::sync::mpsc::Sender<()>),
}

/// Stand in for an upgrade receiver on the far end of a socket pair: read the
/// whole payload, then reply as told.
fn spawn_handoff_peer(
    mut peer: std::os::unix::net::UnixStream,
    reply: PeerReply,
) -> std::thread::JoinHandle<usize> {
    use std::io::{Read as _, Write as _};

    let runtime = tokio::runtime::Handle::current();
    std::thread::spawn(move || {
        if let PeerReply::AckFirst(queued) = &reply {
            peer.write_all(b"ACK").unwrap();
            queued.send(()).unwrap();
        }
        let mut len = [0u8; 4];
        peer.read_exact(&mut len).unwrap();
        let mut state = vec![0u8; usize::try_from(u32::from_be_bytes(len)).unwrap()];
        peer.read_exact(&mut state).unwrap();
        let decoded: HandoffState = rmp_serde::from_slice(&state).unwrap();
        let mut marker = [0u8; 3];
        peer.read_exact(&mut marker).unwrap();
        assert_eq!(&marker, b"fds");
        match reply {
            PeerReply::Ack => peer.write_all(b"ACK").unwrap(),
            PeerReply::HangUp | PeerReply::AckFirst(_) => {}
            PeerReply::SilentThenLate(release, path) => {
                use std::os::fd::AsRawFd as _;

                let _entered = runtime.enter();
                let _publication = crate::handoff::lock_socket_publication(&path).unwrap();
                let mut takeover =
                    ipc_server::SocketTakeover::preserve(&path, std::process::id()).unwrap();
                let (_, _listener) = ipc_server::acquire_server_socket(&path, true).unwrap();
                assert!(!crate::handoff::sender_hung_up(peer.as_raw_fd()));
                takeover.publish().unwrap();
                let _released = release.recv();
                assert!(crate::handoff::sender_hung_up(peer.as_raw_fd()));
                assert!(
                    peer.write_all(b"ACK").is_err(),
                    "an ACK sent after the sender gave up must not be accepted"
                );
                takeover.rollback();
            }
        }
        decoded.sessions.len()
    })
}

// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn paused_reader_acknowledges_and_leaves_pty_output_unread_until_resumed() {
    let fx = LiveReaderFixture::start().await;
    let base = fx.commit().await;
    fx.child_writes(b"before");
    fx.wait_for_commit(base + 6).await;

    let pause =
        ipc_server::pause_pty_readers_for_handoff(&fx.registry, std::time::Duration::from_secs(5))
            .await;
    assert_eq!(pause.len(), 1);
    assert!(fx.attach.exit_gate.is_reader_parked(), "the reader must acknowledge the pause");

    // The snapshot the handoff takes here is the last thing this server may
    // know about the session: output written afterwards belongs to whoever
    // reads next.
    let (sessions, _fds) = ipc_server::serialize_live_for_handoff(&fx.registry).await;
    assert_eq!(sessions.len(), 1);
    fx.child_writes(b"during-pause");
    LiveReaderFixture::let_a_live_reader_run().await;
    assert_eq!(fx.commit().await, base + 6, "a parked reader must not feed the Term");

    drop(pause);
    fx.wait_for_commit(base + 18).await;
    assert!(!fx.attach.exit_gate.is_reader_parked());
    let term = fx.attach.term.lock().await;
    let rows = visible_rows(&term);
    assert_eq!(rows[0], "beforeduring-pause", "resumed output must follow in order: {rows:?}");
}

// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_pending_read_cannot_beat_an_abandoned_pause() {
    let fx = LiveReaderFixture::start().await;
    let base = fx.commit().await;
    fx.child_writes(b"before");
    fx.wait_for_commit(base + 6).await;
    // Do not yield this single-threaded runtime between the pause, the
    // sender giving up on this reader, and the next output becoming ready.
    let gate = &fx.attach.exit_gate;
    let pause = crate::session_exit::ReaderPause::request(vec![Arc::clone(gate)]);
    gate.abandon_pause_wait();
    fx.child_writes(b"after");
    fx.wait_until("reader parked", |fx| fx.attach.exit_gate.is_reader_parked()).await;
    assert_eq!(fx.commit().await, base + 6);
    assert_eq!(fx.read_as_successor(5).await, b"after");
    drop(pause);
}

#[tokio::test]
async fn a_reader_that_cannot_park_in_time_does_not_stall_the_pause() {
    let fx = LiveReaderFixture::start().await;
    let base = fx.commit().await;

    // Wedge the reader mid-chunk: it has taken the bytes off the PTY and is
    // waiting on a Term lock this test holds, so it cannot acknowledge. It
    // takes the image seam before the Term, so a held seam marks the spot.
    let term_guard = fx.attach.term.lock().await;
    fx.child_writes(b"wedged");
    fx.wait_until("the reader is mid-chunk", |fx| fx.attach.terminal_images.try_lock().is_err())
        .await;

    let started = std::time::Instant::now();
    let pause = ipc_server::pause_pty_readers_for_handoff(
        &fx.registry,
        std::time::Duration::from_millis(50),
    )
    .await;
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "the wait must be bounded");
    assert!(!fx.attach.exit_gate.is_reader_parked(), "a wedged reader cannot have parked");
    assert!(fx.attach.exit_gate.is_pause_requested(), "the request must stay raised");

    // The handoff has snapshotted without it. More output is already waiting
    // when it comes unstuck: it must finish the chunk it had taken and park
    // without settling, because anything it reads now misses the snapshot.
    fx.child_writes(b"more");
    std::thread::sleep(std::time::Duration::from_millis(30));
    drop(term_guard);
    fx.wait_until("the straggler parked", |fx| fx.attach.exit_gate.is_reader_parked()).await;
    assert_eq!(fx.commit().await, base + 6, "a straggler must not read past its snapshot");
    fx.child_writes(b"later");
    LiveReaderFixture::let_a_live_reader_run().await;
    assert_eq!(fx.commit().await, base + 6);

    drop(pause);
    fx.wait_for_commit(base + 15).await;
}

/// Let every ready task run without letting a frozen clock move. Sleeping
/// would: with nothing else to do, tokio jumps a paused clock to the next
/// deadline, and the reader's own deadlines are what these tests hold still.
async fn run_ready_tasks() {
    for _ in 0..128 {
        tokio::task::yield_now().await;
    }
}

/// [`run_ready_tasks`] until `done`, for something that needs the PTY to
/// deliver bytes in between.
async fn run_tasks_until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..2_000_000 {
        if done() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("timed out waiting until {what}");
}

/// A reader whose settle has just ended with `open` read and nothing after
/// it: the clock is frozen at the moment it starts waiting for the rest of
/// the sequence, so the test decides what arrives next.
async fn settled_inside_a_sequence(
    open: &[u8],
) -> (LiveReaderFixture, u64, crate::session_exit::ReaderPause) {
    let fx = LiveReaderFixture::start().await;
    let base = fx.commit().await;
    fx.child_writes(open);
    let read = base + u64::try_from(open.len()).unwrap();
    fx.wait_for_commit(read).await;

    let pause = crate::session_exit::ReaderPause::request(vec![Arc::clone(&fx.attach.exit_gate)]);
    tokio::time::pause();
    run_ready_tasks().await;
    // Longer than the reader's quiet gap, far shorter than its settle.
    tokio::time::advance(std::time::Duration::from_millis(6)).await;
    run_ready_tasks().await;
    assert!(!fx.attach.exit_gate.is_reader_parked(), "a reader parked inside a sequence");
    (fx, read, pause)
}

/// The parser's partial state does not cross a handoff, so a reader that
/// parks inside a sequence leaves its successor the tail of it to draw as
/// text. The reader reads to the end of the sequence and not a byte further.
// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_sequence_the_settle_ended_inside_is_finished_before_the_reader_parks() {
    let (fx, read, pause) = settled_inside_a_sequence(b"before\x1b[3").await;

    // The rest of the sequence arrives with more output right behind it.
    fx.child_writes(b"1mAFTER");
    run_tasks_until("the reader parked", || fx.attach.exit_gate.is_reader_parked()).await;
    tokio::time::resume();

    assert_eq!(fx.commit().await, read + 2, "only the sequence's last two bytes were read");
    assert_eq!(fx.read_as_successor(5).await, b"AFTER", "what follows is the successor's");
    let term = fx.attach.term.lock().await;
    assert_eq!(visible_rows(&term)[0], "before", "nothing of the sequence was drawn as text");
    drop(term);
    drop(pause);
}

/// A multi-byte character is the same case: its first byte alone is state
/// only this reader's parser has.
// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_character_the_settle_ended_inside_is_finished_before_the_reader_parks() {
    let (fx, read, pause) = settled_inside_a_sequence(b"caf\xc3").await;

    fx.child_writes(b"\xa9 AFTER");
    run_tasks_until("the reader parked", || fx.attach.exit_gate.is_reader_parked()).await;
    tokio::time::resume();

    assert_eq!(fx.commit().await, read + 1);
    assert_eq!(fx.read_as_successor(6).await, b" AFTER");
    let term = fx.attach.term.lock().await;
    assert_eq!(visible_rows(&term)[0], "caf\u{e9}");
    drop(term);
    drop(pause);
}

/// The reader does not chase a sequence without end. Inside a string that
/// keeps coming, an image payload for one, it stops at its byte budget and
/// parks where it is, which is what every park inside a sequence did before.
// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_string_longer_than_the_align_budget_is_left_open_and_the_reader_parks() {
    let (fx, read, pause) = settled_inside_a_sequence(b"\x1b_G").await;

    let child = fx.child_writes_in_background(vec![b'a'; 5000]);
    run_tasks_until("the reader parked", || fx.attach.exit_gate.is_reader_parked()).await;
    tokio::time::resume();

    assert_eq!(fx.commit().await, read + 4096, "the reader read past its byte budget");
    assert_eq!(fx.read_as_successor(904).await, [b'a'; 904]);
    child.join().unwrap();
    drop(pause);
}

/// What a shell's preexec hook prints before it starts Claude Code, which is
/// what turns the picker filter on for a session.
const CLAUDE_ARMED: &[u8] = b"\x1b]1337;ScribeAiLaunch=claude_code\x07";

/// The picker filter's 18-byte signature: `❯`, two control sequences, `…`
/// and an erase-to-end-of-line. Five whole sequences.
const PICKER_SIGNATURE: &[u8] = b"\xe2\x9d\xaf\x1b[3C\x1b[39m\xe2\x80\xa6\x1b[K";

/// A Claude session that has printed `before` and the first `held` bytes of
/// the picker signature. Returns the Term commit at that moment: the filter
/// is withholding the `held` bytes, so they are not in it.
async fn claude_session_holding(held: usize) -> (LiveReaderFixture, u64) {
    let fx = LiveReaderFixture::start().await;
    let armed = fx.commit().await + u64::try_from(CLAUDE_ARMED.len()).unwrap();
    // The filter is on from the read after the one that carried this.
    fx.child_writes(CLAUDE_ARMED);
    fx.wait_for_commit(armed).await;
    fx.child_writes(b"before");
    fx.child_writes(&PICKER_SIGNATURE[..held]);
    fx.wait_for_commit(armed + 6).await;
    (fx, armed + 6)
}

/// A Claude session whose settle has just ended `held` bytes into the picker
/// signature, with the clock frozen. Returns the Term commit at that moment:
/// the filter is withholding the `held` bytes, so they are not in it.
async fn settled_inside_the_picker_signature(
    held: usize,
) -> (LiveReaderFixture, u64, crate::session_exit::ReaderPause) {
    let (fx, read) = claude_session_holding(held).await;

    let pause = crate::session_exit::ReaderPause::request(vec![Arc::clone(&fx.attach.exit_gate)]);
    tokio::time::pause();
    run_ready_tasks().await;
    tokio::time::advance(std::time::Duration::from_millis(6)).await;
    run_ready_tasks().await;
    assert!(!fx.attach.exit_gate.is_reader_parked(), "a reader parked with {held} bytes withheld");
    (fx, read, pause)
}

/// Being between sequences is not enough when a filter is withholding bytes.
/// The picker filter's signature is five whole sequences, so at four points
/// the stream is between sequences while three to fifteen bytes are in
/// neither the Term nor the kernel. A reader that parked there lost them on a
/// committed handoff. It reads on, a sequence at a time, until the filter has
/// seen the whole signature, and leaves what follows unread.
// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_signature_the_picker_filter_is_holding_is_completed_before_the_reader_parks() {
    for held in [3, 7, 12, 15] {
        let (fx, read, pause) = settled_inside_the_picker_signature(held).await;

        fx.child_writes(&PICKER_SIGNATURE[held..]);
        fx.child_writes(b"AFTER");
        run_tasks_until("the reader parked", || fx.attach.exit_gate.is_reader_parked()).await;
        tokio::time::resume();

        // The filter replaces a whole signature with as many NULs.
        let signature = u64::try_from(PICKER_SIGNATURE.len()).unwrap();
        assert_eq!(fx.commit().await, read + signature, "{held} bytes were held");
        assert_eq!(fx.read_as_successor(5).await, b"AFTER", "{held} bytes were held");
        drop(pause);
    }
}

/// When what follows is not the signature after all, the filter lets go of
/// what it held, and that is as good an end: the bytes are in the Term.
// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn bytes_the_picker_filter_lets_go_of_reach_the_term_before_the_reader_parks() {
    for held in [3, 7, 12, 15] {
        let (fx, read, pause) = settled_inside_the_picker_signature(held).await;

        fx.child_writes(b"zAFTER");
        run_tasks_until("the reader parked", || fx.attach.exit_gate.is_reader_parked()).await;
        tokio::time::resume();

        let released = u64::try_from(held + 1).unwrap();
        assert_eq!(fx.commit().await, read + released, "{held} bytes were held");
        assert_eq!(fx.read_as_successor(5).await, b"AFTER", "{held} bytes were held");
        drop(pause);
    }
}

/// If nothing more arrives the reader parks all the same, with the bytes
/// still withheld. A failed handoff resumes and they are released by the next
/// output; a committed one loses them.
// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_signature_that_stops_short_does_not_hold_the_park() {
    let (fx, read) = claude_session_holding(7).await;

    let started = std::time::Instant::now();
    let pause =
        ipc_server::pause_pty_readers_for_handoff(&fx.registry, std::time::Duration::from_secs(5))
            .await;
    assert!(fx.attach.exit_gate.is_reader_parked(), "the reader must park all the same");
    assert!(started.elapsed() < std::time::Duration::from_secs(1), "the park waited on the filter");
    assert_eq!(fx.commit().await, read, "the withheld bytes are not in the Term");

    // The handoff fails: the reader resumes and the next output releases them.
    drop(pause);
    fx.child_writes(b"z");
    fx.wait_for_commit(read + 8).await;
}

/// Nor does it wait for one: a string its program never terminates costs the
/// park a bounded moment, far inside what the handoff allows a reader.
// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_sequence_whose_end_never_arrives_does_not_hold_the_park() {
    let fx = LiveReaderFixture::start().await;
    let base = fx.commit().await;
    let open: &[u8] = b"x\x1b]0;never terminated";
    let read = base + u64::try_from(open.len()).unwrap();
    fx.child_writes(open);
    fx.wait_for_commit(read).await;

    let started = std::time::Instant::now();
    let pause =
        ipc_server::pause_pty_readers_for_handoff(&fx.registry, std::time::Duration::from_secs(5))
            .await;
    assert!(fx.attach.exit_gate.is_reader_parked(), "the reader must park all the same");
    assert!(started.elapsed() < std::time::Duration::from_secs(1), "the park waited on the string");

    fx.child_writes(b"later");
    LiveReaderFixture::let_a_live_reader_run().await;
    assert_eq!(fx.commit().await, read, "a parked reader read on");
    drop(pause);
}

// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn an_unacknowledged_handoff_resumes_the_readers() {
    let fx = LiveReaderFixture::start().await;
    let base = fx.commit().await;
    let ci = crate::github_ci::GithubCiTrackerHandle::default();
    let transfers = new_transfer_gate();
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let peer = spawn_handoff_peer(theirs, PeerReply::HangUp);

    let done =
        crate::handoff::hand_off_to_peer(OwnedFd::from(ours), fx.sources(&ci, &transfers)).await;

    assert!(!done, "a peer that hangs up without an ACK did not take over");
    assert_eq!(peer.join().unwrap(), 1, "the peer was sent the session before it hung up");
    assert!(!fx.attach.exit_gate.is_pause_requested(), "a failed handoff must lift the pause");
    // This server keeps serving, so its panes must keep moving.
    fx.child_writes(b"still-here");
    fx.wait_for_commit(base + 10).await;
}

// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn an_acknowledged_handoff_leaves_the_readers_parked_for_the_successor() {
    let fx = LiveReaderFixture::start().await;
    let base = fx.commit().await;
    let ci = crate::github_ci::GithubCiTrackerHandle::default();
    let transfers = new_transfer_gate();
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let peer = spawn_handoff_peer(theirs, PeerReply::Ack);

    let done =
        crate::handoff::hand_off_to_peer(OwnedFd::from(ours), fx.sources(&ci, &transfers)).await;

    assert!(done, "an acknowledged handoff is complete");
    assert_eq!(peer.join().unwrap(), 1);
    assert!(fx.attach.exit_gate.is_reader_parked(), "the readers must stay parked after the ACK");
    // Output from here on is the successor's to read; this process must not
    // take it off the shared PTY on its way out.
    fx.child_writes(b"for-successor");
    LiveReaderFixture::let_a_live_reader_run().await;
    assert_eq!(fx.commit().await, base);
    assert_eq!(
        fx.read_as_successor(13).await,
        b"for-successor",
        "the output must still be in the PTY for the successor to read"
    );
}

// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_pause_applies_a_synchronized_update_the_reader_was_still_buffering() {
    const BEGIN_SYNC: &[u8] = b"\x1b[?2026h";
    const END_SYNC: &[u8] = b"\x1b[?2026l";
    let fx = LiveReaderFixture::start().await;
    let base = fx.commit().await;

    // A frame split across reads: the processor buffers everything after the
    // begin marker until the end marker or its 150 ms timeout, so these bytes
    // are off the PTY but not yet in the Term.
    fx.child_writes(BEGIN_SYNC);
    fx.child_writes(b"frame-part-one");
    let buffered = base + 8 + 14;
    // At least, not exactly: on a stalled machine the processor's own
    // timeout may flush before this looks, which adds its one commit step
    // early and changes nothing asserted below.
    fx.wait_until("the frame was consumed", |fx| fx.attach.term_commit.get() >= buffered).await;

    let pause =
        ipc_server::pause_pty_readers_for_handoff(&fx.registry, std::time::Duration::from_secs(5))
            .await;
    assert!(fx.attach.exit_gate.is_reader_parked());
    {
        // A parked reader never reaches the sync timeout, so the park itself
        // must have put the consumed bytes into the Term the handoff
        // snapshots. The flush counts as one commit step.
        let term = fx.attach.term.lock().await;
        let rows = visible_rows(&term);
        assert_eq!(rows[0], "frame-part-one", "consumed bytes must be in the Term: {rows:?}");
        assert_eq!(fx.attach.term_commit.get(), buffered + 1);
    }

    // The rest of the frame is the successor's to read, whole and in order.
    fx.child_writes(b"-two");
    fx.child_writes(END_SYNC);
    LiveReaderFixture::let_a_live_reader_run().await;
    assert_eq!(fx.commit().await, buffered + 1, "a parked reader must not take the rest");

    // On a failed handoff this server picks the frame up where it left off.
    drop(pause);
    fx.wait_for_commit(buffered + 1 + 4 + 8).await;
    let term = fx.attach.term.lock().await;
    let rows = visible_rows(&term);
    assert_eq!(rows[0], "frame-part-one-two", "the frame must continue in order: {rows:?}");
}

/// A synchronized update is held back whole, its title and its queries with
/// it. Whether a pause or the update's own timeout flushes it, the title must
/// reach the session and the program its answer, with no further output.
// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_flushed_synchronized_update_delivers_the_title_and_the_answer_it_held() {
    use tokio::io::AsyncReadExt as _;

    const FRAME: &[u8] = b"\x1b[?2026h\x1b]2;held title\x07\x1b[c";
    for at_a_pause in [true, false] {
        let fx = LiveReaderFixture::start().await;
        let mut attributes = rustix::termios::tcgetattr(&fx.slave).unwrap();
        attributes.make_raw();
        let now = rustix::termios::OptionalActions::Now;
        rustix::termios::tcsetattr(&fx.slave, now, &attributes).unwrap();
        let program = fx.slave.try_clone().unwrap();
        let mut program = scribe_pty::async_fd::AsyncPtyFd::new(program).unwrap();
        let held = fx.commit().await + FRAME.len() as u64;
        fx.child_writes(FRAME);
        fx.wait_until("the frame was consumed", |fx| fx.attach.term_commit.get() >= held).await;

        let limit = std::time::Duration::from_secs(5);
        let _parked = if at_a_pause {
            Some(ipc_server::pause_pty_readers_for_handoff(&fx.registry, limit).await)
        } else {
            None
        };

        let title = async || {
            let (mut sessions, _) = ipc_server::serialize_live_for_handoff(&fx.registry).await;
            sessions.remove(0).title
        };
        let mut tries = 0;
        while tries < 200 && title().await.is_none() {
            tries += 1;
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(title().await.as_deref(), Some("held title"), "at a pause: {at_a_pause}");
        let mut answer = [0u8; 32];
        let answered = tokio::time::timeout(limit, program.read(&mut answer)).await;
        let read = answered.expect("the query was left unanswered").unwrap();
        assert!(answer[..read].starts_with(b"\x1b[?"), "{:?}", &answer[..read]);
    }
}

// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_second_attempt_right_after_a_failed_one_finds_the_reader_still_at_rest() {
    let fx = LiveReaderFixture::start().await;
    let base = fx.commit().await;
    let first =
        ipc_server::pause_pty_readers_for_handoff(&fx.registry, std::time::Duration::from_secs(5))
            .await;
    assert!(fx.attach.exit_gate.is_reader_parked());

    // Output is waiting when the first attempt fails and the next one begins
    // before the reader has run again. Its acknowledgement is still up, the
    // second attempt takes it, and that is only right if the reader reads
    // nothing: not now, and not in a fresh settle either.
    fx.child_writes(b"between-attempts");
    std::thread::sleep(std::time::Duration::from_millis(30));
    drop(first);
    let second = crate::session_exit::ReaderPause::request(vec![Arc::clone(&fx.attach.exit_gate)]);
    assert_eq!(second.wait_parked(std::time::Duration::from_secs(5)).await, 0);

    LiveReaderFixture::let_a_live_reader_run().await;
    assert_eq!(fx.commit().await, base, "the reader must have read nothing between attempts");

    drop(second);
    fx.wait_for_commit(base + 16).await;
}

// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_pause_lets_a_sequence_split_across_reads_finish_before_parking() {
    let fx = LiveReaderFixture::start().await;
    let base = fx.commit().await;

    // The reader has consumed the first byte of a three-byte character; the
    // text parser is holding it, and parser state does not cross a handoff.
    fx.child_writes(b"ab\xe2");
    fx.wait_for_commit(base + 3).await;

    // The pause request and the rest of the character land together, before
    // the reader runs again. The sleep blocks this single-threaded runtime,
    // so only the kernel moves: it gets the bytes onto the master.
    let pause = crate::session_exit::ReaderPause::request(vec![Arc::clone(&fx.attach.exit_gate)]);
    fx.child_writes(b"\x94\x80");
    std::thread::sleep(std::time::Duration::from_millis(30));

    assert_eq!(pause.wait_parked(std::time::Duration::from_secs(5)).await, 0);
    assert_eq!(fx.commit().await, base + 5, "output already arriving must be taken first");
    let term = fx.attach.term.lock().await;
    let rows = visible_rows(&term);
    assert_eq!(rows[0], "ab\u{2500}", "the character must be whole in the snapshot: {rows:?}");
}

// @lat: [[server#Server#Handoff#Reader Pause]]
#[tokio::test]
async fn a_session_created_after_the_pause_went_out_is_paused_before_its_snapshot() {
    let first = LiveReaderFixture::start().await;
    let ci = crate::github_ci::GithubCiTrackerHandle::default();
    let transfers = new_transfer_gate();
    let mut pause = ipc_server::pause_pty_readers_for_handoff(
        &first.registry,
        std::time::Duration::from_secs(5),
    )
    .await;
    assert_eq!(pause.len(), 1);

    // A create lands between the pause and the snapshot: its reader was never
    // asked to stop, yet the snapshot is about to carry it.
    let late =
        LiveReaderFixture::start_in(Arc::clone(&first.registry), Arc::clone(&first.workspaces))
            .await;
    let metadata = b"\x1b]2;late title\x07\x1b]7;file://localhost/work/late\x07";
    let base = late.commit().await + metadata.len() as u64;
    assert!(!late.attach.exit_gate.is_pause_requested());
    // The reader can consume this only once the snapshot extends the pause.
    late.child_writes(metadata);

    let (state, fds) =
        crate::handoff::serialize_state_for_handoff(first.sources(&ci, &transfers), &mut pause)
            .await;

    assert_eq!(state.sessions.len(), 2);
    assert_eq!(fds.len(), 2);
    assert_eq!(pause.len(), 2, "the pause must cover every session the payload carries");
    assert!(late.attach.exit_gate.is_reader_parked(), "it must be parked before its snapshot");
    assert_eq!(late.commit().await, base);
    let sent = state.sessions.iter().find(|s| s.session_id == late.attach.session_id).unwrap();
    assert_eq!(sent.title.as_deref(), Some("late title"));
    assert_eq!(sent.cwd.as_deref(), Some(std::path::Path::new("/work/late")));
    late.child_writes(b"after-snapshot");
    LiveReaderFixture::let_a_live_reader_run().await;
    assert_eq!(late.commit().await, base, "the late session's output belongs to the successor");

    // And it shares the fate of the rest: a failed handoff resumes it too.
    drop(pause);
    late.wait_for_commit(base + 14).await;
    assert!(!first.attach.exit_gate.is_pause_requested());
}

#[tokio::test]
async fn the_shared_collector_does_not_pause_readers_for_the_crash_dump() {
    let fx = LiveReaderFixture::start().await;
    let base = fx.commit().await;
    let ci = crate::github_ci::GithubCiTrackerHandle::default();
    let transfers = new_transfer_gate();

    let (state, _fds) =
        crate::handoff::serialize_state(&fx.registry, &fx.workspaces, &ci, &transfers).await;

    assert_eq!(state.sessions.len(), 1);
    assert!(!fx.attach.exit_gate.is_pause_requested(), "the dump path must leave readers live");
    fx.child_writes(b"live");
    fx.wait_for_commit(base + 4).await;
}

// @lat: [[lat.md/test#Test Harness#Server handoff#Crash dump re-encodes only changed sessions]]
#[tokio::test]
async fn the_crash_dump_reuses_the_replay_of_an_unchanged_session_only() {
    let fx = LiveReaderFixture::start().await;
    let mut replays = crate::state_dump::ReplayCache::new();
    let mut dumped = async || {
        let collect = ipc_server::serialize_live_for_dump(&fx.registry, &mut replays);
        let collected = tokio::time::timeout(std::time::Duration::from_secs(5), collect).await;
        let (mut sessions, _) = collected.expect("the dump waited for the Term lock");
        sessions.pop().map(|session| (session.cols, session.session_replay.expect("a replay")))
    };
    let (cols, first) = dumped().await.unwrap();

    // A held Term lock shows the unchanged session is not even locked.
    let held = fx.attach.term.lock().await;
    let (same_cols, reused) = dumped().await.unwrap();
    drop(held);
    assert!(Arc::ptr_eq(&first, &reused));
    assert_eq!(same_cols, cols);
    let (mut handed, _) = ipc_server::serialize_live_for_handoff(&fx.registry).await;
    let handed = handed.remove(0).session_replay.unwrap();
    assert!(!Arc::ptr_eq(&first, &handed), "a handoff must not depend on the cache");

    let base = fx.commit().await;
    fx.child_writes(b"new-output");
    fx.wait_for_commit(base + 10).await;
    let (_, fed) = dumped().await.unwrap();
    let ansi = scribe_common::screen_replay::decompress_session_replay(&fed).unwrap();
    assert!(String::from_utf8_lossy(&ansi).contains("new-output"));

    // A resize carries no output, so the attach cursor stays where it is.
    let target = ipc_server::TerminalGridTarget {
        session_id: fx.attach.session_id,
        term: Arc::clone(&fx.attach.term),
        term_commit: Arc::clone(&fx.attach.term_commit),
        images: Arc::clone(&fx.attach.terminal_images),
        client_writer: Arc::clone(&fx.attach.client_writer),
        sharing: Arc::clone(&fx.attach.image_sharing),
    };
    let size = scribe_common::protocol::TerminalSize {
        cols: cols - 1,
        rows: 24,
        cell_width: 8,
        cell_height: 16,
    };
    assert!(ipc_server::resize_term(&target, size).await);
    let (resized_cols, resized) = dumped().await.unwrap();
    assert_eq!((resized_cols, resized.cols), (cols - 1, cols - 1));
    assert_eq!(fx.commit().await, base + 10);

    fx.registry.write().await.clear();
    assert!(dumped().await.is_none());
    assert!(replays.is_empty(), "a session that is gone must not keep its replay");
}

// ── Sender listener and bounded socket I/O ──────────────────────

/// A fresh private directory for one test's handoff socket.
fn handoff_test_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("scribe-handoff-{tag}-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&dir));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The sender's sources over a server with no sessions.
struct EmptyServer {
    registry: LiveSessionRegistry,
    workspaces: Arc<RwLock<WorkspaceManager>>,
    ci: crate::github_ci::GithubCiTrackerHandle,
    transfers: crate::workspace_transfer::TransferGate,
}

impl EmptyServer {
    fn new() -> Self {
        Self {
            registry: ipc_server::new_live_session_registry(),
            workspaces: Arc::new(RwLock::new(WorkspaceManager::new(vec![]))),
            ci: crate::github_ci::GithubCiTrackerHandle::default(),
            transfers: new_transfer_gate(),
        }
    }

    fn sources(&self) -> crate::handoff::HandoffSources<'_> {
        crate::handoff::HandoffSources {
            live_sessions: &self.registry,
            workspace_manager: &self.workspaces,
            github_ci_tracker: &self.ci,
            workspace_transfers: &self.transfers,
            timeouts: TEST_TIMEOUTS,
        }
    }
}

/// Two refused peers in a row, on a single-threaded runtime: the listener
/// must hang up on each and yield in between.
async fn refuse_two_peers(path: std::path::PathBuf) {
    use std::io::Read as _;

    let server = EmptyServer::new();
    let listener = crate::handoff::prepare_handoff_listener(&path).unwrap();
    let serve = crate::handoff::wait_for_successful_handoff(&listener, &path, server.sources());
    tokio::pin!(serve);
    for attempt in 0..2 {
        // This test binary is not a server running `--upgrade`, so peer
        // verification refuses it: exactly the failed-attempt path.
        let mut client = std::os::unix::net::UnixStream::connect(&path).unwrap();
        tokio::select! {
            result = &mut serve => panic!("a refused peer must not end the listener: {result:?}"),
            () = tokio::time::sleep(std::time::Duration::from_millis(200)) => {}
        }
        client.set_nonblocking(true).unwrap();
        let mut byte = [0u8; 1];
        assert_eq!(
            client.read(&mut byte).unwrap(),
            0,
            "attempt {attempt}: a refused peer must be hung up on"
        );
    }
}

/// Run an async test body on its own thread and single-threaded runtime, and
/// fail with `hung` if it has not finished after twenty seconds.
///
/// For tests that guard against a blocking call that never returns. Such a
/// call parks the very thread a timer or `tokio::time::timeout` would fire
/// on, so inside an ordinary `#[tokio::test]` the regression hangs the suite
/// instead of failing it. The watchdog here waits on a different thread.
fn run_or_fail_if_hung<Body, Fut>(hung: &str, body: Body)
where
    Body: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()>,
{
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(body());
        let _sent = finished_tx.send(());
    });

    match finished_rx.recv_timeout(std::time::Duration::from_secs(20)) {
        // A dropped sender means the body panicked: the join reports it.
        Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => worker.join().unwrap(),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("{hung}"),
    }
}

// @lat: [[server#Server#Handoff#Sender Bounds]]
#[test]
fn a_refused_peer_returns_the_handoff_listener_to_service_without_blocking() {
    let dir = handoff_test_dir("refused");
    let path = dir.join("handoff.sock");
    // A listener that parks its thread in accept(2) between peers never
    // reaches the end of this body.
    run_or_fail_if_hung("the handoff listener blocked its runtime thread between peers", || {
        refuse_two_peers(path)
    });
    drop(std::fs::remove_dir_all(&dir));
}

/// The accepted peer must never be inheritable. This holds on every
/// platform; that Linux gets there in one call rather than two is not
/// something a test can observe.
#[tokio::test]
async fn an_accepted_handoff_peer_is_close_on_exec() {
    use nix::fcntl::{FcntlArg, FdFlag, fcntl};

    let dir = handoff_test_dir("cloexec");
    let path = dir.join("handoff.sock");
    let listener = crate::handoff::prepare_handoff_listener(&path).unwrap();
    let _client = std::os::unix::net::UnixStream::connect(&path).unwrap();

    let peer = crate::handoff::accept_cloexec(listener.get_ref()).unwrap();

    let flags = FdFlag::from_bits_truncate(fcntl(&peer, FcntlArg::F_GETFD).unwrap());
    assert!(flags.contains(FdFlag::FD_CLOEXEC), "the handoff peer socket must not be inheritable");
    drop(std::fs::remove_dir_all(&dir));
}

// @lat: [[server#Server#Handoff#Sender Bounds]]
#[tokio::test]
async fn a_handoff_listener_that_cannot_start_is_not_a_completed_handoff() {
    // The socket's parent is a regular file, so the listener cannot be set up.
    let dir = handoff_test_dir("unbindable");
    let not_a_dir = dir.join("not-a-dir");
    std::fs::write(&not_a_dir, b"").unwrap();
    let path = not_a_dir.join("handoff.sock");
    let server = EmptyServer::new();

    let outcome = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        crate::handoff::until_handoff_completes(&path, server.sources()),
    )
    .await;

    assert!(
        outcome.is_err(),
        "a listener failure must park, not report a handoff: the caller would defuse every PTY"
    );
    drop(std::fs::remove_dir_all(&dir));
}

/// A state payload several times larger than a Unix socket buffer.
fn oversized_state() -> Vec<u8> {
    (0..4 * 1024 * 1024u32).map(|i| u8::try_from(i % 251).unwrap()).collect()
}

// @lat: [[server#Server#Handoff#Sender Bounds]]
#[test]
fn the_state_send_survives_short_writes_to_a_slow_receiver() {
    use std::io::Read as _;
    use std::os::fd::AsFd as _;

    let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    // Non-blocking, so the kernel takes what fits and hands back a partial
    // count, then EAGAIN, until the receiver starts draining: the same short
    // writes a signal or a send timeout produces on the blocking socket.
    ours.set_nonblocking(true).unwrap();
    let state = oversized_state();
    let receiver = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(150));
        let mut len = [0u8; 4];
        theirs.read_exact(&mut len)?;
        let mut body = vec![0u8; usize::try_from(u32::from_be_bytes(len)).unwrap()];
        theirs.read_exact(&mut body)?;
        std::io::Result::Ok(body)
    });

    let sent = crate::handoff::send_state_bytes(
        crate::handoff::BoundedStep::new(
            ours.as_fd(),
            std::time::Instant::now() + std::time::Duration::from_secs(20),
        ),
        &state,
    );
    // Closed before the join: if the send stopped short, the receiver sees
    // the end of the stream and the test fails instead of hanging on it.
    drop(ours);
    let body = receiver.join().unwrap();

    sent.unwrap();
    assert!(body.unwrap() == state, "every byte must arrive, in order");
}

// @lat: [[server#Server#Handoff#Sender Bounds]]
#[test]
fn a_state_send_to_a_receiver_that_stopped_reading_ends_at_its_deadline() {
    use std::os::fd::AsFd as _;

    let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    // A long timeout left on the socket by an earlier step must not decide
    // how long this one waits: each attempt is armed with what is left.
    ours.set_write_timeout(Some(std::time::Duration::from_secs(30))).unwrap();
    // Built before the clock starts: generating four megabytes can take
    // longer than the whole step on a busy machine, and a step that is over
    // before its first attempt arms nothing.
    let state = oversized_state();
    let step = std::time::Duration::from_millis(500);
    let started = std::time::Instant::now();

    let error = crate::handoff::send_state_bytes(
        crate::handoff::BoundedStep::new(ours.as_fd(), started + step),
        &state,
    )
    .unwrap_err();

    assert!(error.to_string().contains("timed out"), "unexpected error: {error}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "the step must end at its deadline, not after a full socket timeout"
    );
    let armed = ours.write_timeout().unwrap().expect("a timeout must be armed");
    assert!(armed <= step, "the last wait was armed with {armed:?}, more than the step had left");
}

// @lat: [[server#Server#Handoff#Sender Bounds]]
// @lat: [[test#Test Harness#Server handoff#Upgrade takeover replaces a live socket]]
#[test]
fn a_receiver_that_never_acknowledges_times_out_and_resumes_the_readers() {
    // An unbounded ACK wait blocks in recvmsg for good, on the thread any
    // in-test timeout would need.
    run_or_fail_if_hung("the sender waited for an ACK without a bound", || async {
        let fx = LiveReaderFixture::start().await;
        let base = fx.commit().await;
        let ci = crate::github_ci::GithubCiTrackerHandle::default();
        let transfers = new_transfer_gate();
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let (release, released) = std::sync::mpsc::channel();
        let dir = handoff_test_dir("stall");
        let path = dir.join("server.sock");
        let old = std::os::unix::net::UnixListener::bind(&path).unwrap();
        old.set_nonblocking(true).unwrap();
        let peer = spawn_handoff_peer(theirs, PeerReply::SilentThenLate(released, path.clone()));
        // Handed over for good: the sender closes it when it gives up, and
        // the peer checks below that it did so before returning.
        let ours = OwnedFd::from(ours);
        let timeouts = crate::handoff::HandoffTimeouts {
            ack: std::time::Duration::from_secs(1),
            ..TEST_TIMEOUTS
        };

        let started = std::time::Instant::now();
        let done = crate::handoff::hand_off_with_socket(
            ours,
            fx.sources_with(&ci, &transfers, timeouts),
            &path,
            std::process::id(),
        )
        .await;

        assert!(!done, "a receiver that stays silent has not taken over");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(4),
            "the ACK wait must end at its own bound, not hold the main task"
        );
        assert!(
            !fx.attach.exit_gate.is_pause_requested(),
            "a timed-out handoff must lift the pause"
        );
        let _client = std::os::unix::net::UnixStream::connect(&path).unwrap();
        old.accept().expect("old listener is reachable while the successor is still stopped");
        assert!(crate::handoff::lock_socket_publication(&path).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "only socket and lock remain");

        // A late rollback must not undo a subsequent legacy handoff.
        let next_path = dir.join("next.sock");
        let next = std::os::unix::net::UnixListener::bind(&next_path).unwrap();
        std::fs::rename(next_path, &path).unwrap();
        release.send(()).unwrap();
        assert_eq!(peer.join().unwrap(), 1);
        let _next_client = std::os::unix::net::UnixStream::connect(&path).unwrap();
        next.set_nonblocking(true).unwrap();
        next.accept().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        fx.child_writes(b"still-here");
        fx.wait_for_commit(base + 10).await;
    });
}

// @lat: [[test#Test Harness#Server handoff#Upgrade takeover replaces a live socket]]
#[test]
fn an_ack_lost_at_close_cannot_take_ownership_after_sender_rollback() {
    use std::os::fd::AsRawFd as _;

    run_or_fail_if_hung("receiver waited forever after sender rollback", || async {
        let dir = handoff_test_dir("lost-ack");
        let path = dir.join("server.sock");
        let lock = || std::fs::File::create(dir.join("server.lock")).unwrap();
        let predecessor = lock();
        predecessor.try_lock().unwrap();
        let old = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let pid = std::process::id();
        let sender = ipc_server::SocketTakeover::preserve(&path, pid).unwrap();
        let status = crate::updater::post_upgrade::InstallerStatus::new(dir.clone(), pid);
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let (_listener, receiver) =
            crate::handoff::acknowledge_handoff(ours.as_raw_fd(), &status, &path).unwrap();
        // Model the macOS gap: the send succeeded, but the sender never read it.
        drop(theirs);
        sender.rollback();
        assert!(crate::handoff::wait_for_handoff_lock(lock(), &receiver).is_err());
        drop(predecessor);
        assert!(crate::handoff::wait_for_handoff_lock(lock(), &receiver).is_err());
        let _client = std::os::unix::net::UnixStream::connect(&path).unwrap();
        old.set_nonblocking(true).unwrap();
        old.accept().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    });
}

// @lat: [[test#Test Harness#Server handoff#Upgrade takeover replaces a live socket]]
#[test]
fn a_slow_predecessor_delays_ownership_without_refusing_it() {
    run_or_fail_if_hung("receiver never took the released lock", || async {
        let dir = handoff_test_dir("slow-exit");
        let path = dir.join("server.sock");
        let lock = || std::fs::File::create(dir.join("server.lock")).unwrap();
        let predecessor = lock();
        predecessor.try_lock().unwrap();
        let _old = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let mut receiver = ipc_server::SocketTakeover::preserve(&path, std::process::id()).unwrap();
        let (_, _listener) = ipc_server::acquire_server_socket(&path, true).unwrap();
        receiver.publish().unwrap();

        let delay = std::time::Duration::from_millis(100);
        let started = std::time::Instant::now();
        let exiting = std::thread::spawn(move || {
            std::thread::sleep(delay);
            drop(predecessor);
        });
        let _owned = crate::handoff::wait_for_handoff_lock(lock(), &receiver).unwrap();
        assert!(started.elapsed() >= delay, "the predecessor still held the lock");
        assert!(lock().try_lock().is_err(), "the successor must hold the singleton lock");
        exiting.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    });
}

// @lat: [[test#Test Harness#Server handoff#Upgrade takeover replaces a live socket]]
#[tokio::test]
async fn a_late_rollback_with_a_legacy_sender_leaves_the_newer_listener_alone() {
    let dir = handoff_test_dir("legacy");
    let path = dir.join("server.sock");
    let _old = std::os::unix::net::UnixListener::bind(&path).unwrap();
    // A legacy sender never consumes the receiver's rollback link.
    let mut late = ipc_server::SocketTakeover::preserve(&path, std::process::id()).unwrap();
    let (_, _stalled) = ipc_server::acquire_server_socket(&path, true).unwrap();
    late.publish().unwrap();

    let next_path = dir.join("next.sock");
    let next = std::os::unix::net::UnixListener::bind(&next_path).unwrap();
    std::fs::rename(next_path, &path).unwrap();
    late.rollback();

    let _client = std::os::unix::net::UnixStream::connect(&path).unwrap();
    next.set_nonblocking(true).unwrap();
    next.accept().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

// @lat: [[test#Test Harness#Server handoff#Upgrade takeover replaces a live socket]]
#[test]
fn a_failed_rollback_keeps_the_link_for_the_other_peer() {
    let dir = handoff_test_dir("retry");
    let path = dir.join("server.sock");
    let old = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let sender = ipc_server::SocketTakeover::preserve(&path, 7).unwrap();
    let receiver = ipc_server::SocketTakeover::preserve(&path, 7).unwrap();

    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap(); // Force rename to fail even when running as root.
    sender.rollback();
    std::fs::remove_dir(&path).unwrap();
    receiver.rollback();

    let _client = std::os::unix::net::UnixStream::connect(&path).unwrap();
    old.set_nonblocking(true).unwrap();
    old.accept().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

// ── Giving up on a receiver without two owners ──────────────────

// @lat: [[server#Server#Handoff#Sender Bounds]]
#[test]
fn an_ack_that_arrived_as_the_sender_gave_up_still_completes_the_handoff() {
    use std::io::Write as _;

    let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    // The receiver's send succeeded, so it believes it has taken over.
    theirs.write_all(b"ACK").unwrap();

    assert!(
        crate::handoff::close_peer_unless_acknowledged(OwnedFd::from(ours)),
        "an ACK the kernel accepted commits the handoff, however late it was read"
    );
}

// @lat: [[server#Server#Handoff#Sender Bounds]]
#[test]
fn a_sender_that_gave_up_has_closed_its_end_and_cannot_be_acknowledged() {
    use std::io::Write as _;
    use std::os::fd::AsRawFd as _;

    let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    assert!(!crate::handoff::sender_hung_up(theirs.as_raw_fd()), "a waiting sender is not gone");

    // Consumed: giving up closes the socket, which is what refuses a later
    // ACK on every platform.
    assert!(
        !crate::handoff::close_peer_unless_acknowledged(OwnedFd::from(ours)),
        "nothing was acknowledged"
    );

    assert!(
        crate::handoff::sender_hung_up(theirs.as_raw_fd()),
        "the receiver must see the hang-up before it renames its listener over the socket"
    );
    assert!(theirs.write_all(b"ACK").is_err(), "a late ACK must be refused, not queued");
}

/// Linux closes the gap between the last look and the refusal: what was
/// queued before the shutdown is still read after it. Other platforms have
/// no such step; see `close_peer_unless_acknowledged`.
// @lat: [[server#Server#Handoff#Sender Bounds]]
#[cfg(target_os = "linux")]
#[test]
fn on_linux_an_ack_queued_before_the_shutdown_is_still_found() {
    use std::io::Write as _;

    let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    theirs.write_all(b"ACK").unwrap();

    assert!(crate::handoff::refuse_then_look_again(&OwnedFd::from(ours)));
}

/// And after the shutdown a send fails, with this side's descriptor still
/// open. macOS accepts and drops such a send, which is why the close, not
/// the shutdown, is the refusal everywhere.
// @lat: [[server#Server#Handoff#Sender Bounds]]
#[cfg(target_os = "linux")]
#[test]
fn on_linux_the_shutdown_alone_refuses_a_later_ack() {
    use std::io::Write as _;

    let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let ours = OwnedFd::from(ours);

    assert!(!crate::handoff::refuse_then_look_again(&ours));
    assert!(theirs.write_all(b"ACK").is_err(), "a send after the shutdown must fail");
    drop(ours);
}

// @lat: [[server#Server#Handoff#Sender Bounds]]
#[test]
fn an_ack_already_queued_when_the_wait_gives_up_commits_the_whole_handoff() {
    // A regression that blocks here, rather than one that returns `false`,
    // would park the thread an in-test timeout runs on.
    run_or_fail_if_hung("the late-ACK path did not return", || async {
        let fx = LiveReaderFixture::start().await;
        let base = fx.commit().await;
        let ci = crate::github_ci::GithubCiTrackerHandle::default();
        let transfers = new_transfer_gate();
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let (queued, ack_queued) = std::sync::mpsc::channel();
        let peer = spawn_handoff_peer(theirs, PeerReply::AckFirst(queued));
        ack_queued.recv().unwrap();
        // No time at all to wait for the ACK: the wait fails at once, and the
        // only thing that can complete the handoff is the last look.
        let timeouts =
            crate::handoff::HandoffTimeouts { ack: std::time::Duration::ZERO, ..TEST_TIMEOUTS };

        let done = crate::handoff::hand_off_to_peer(
            OwnedFd::from(ours),
            fx.sources_with(&ci, &transfers, timeouts),
        )
        .await;

        assert!(done, "the receiver's ACK was accepted, so it has taken over");
        assert_eq!(peer.join().unwrap(), 1);
        assert!(
            fx.attach.exit_gate.is_pause_requested() && fx.attach.exit_gate.is_reader_parked(),
            "a completed handoff must leave the readers parked for the successor"
        );
        fx.child_writes(b"for-successor");
        LiveReaderFixture::let_a_live_reader_run().await;
        assert_eq!(fx.commit().await, base, "this server must not read what the successor owns");
    });
}
