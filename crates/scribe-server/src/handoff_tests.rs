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
        session_id: SessionId::new(),
        workspace_id: WorkspaceId::new(),
        child_pid: std::process::id(),
        child_identity: crate::child_identity::read_child_identity(std::process::id()),
        cols: snap.cols,
        rows: snap.rows,
        cell_width: 1,
        cell_height: 1,
        snapshot: None,
        session_replay: Some(replay),
        title: None,
        icon_title: None,
        shell_name: String::from("zsh"),
        task_label: None,
        codex_task_label: None,
        cwd: None,
        cwd_reported: None,
        context: None,
        ai_state: None,
        ai_provider_hint: None,
        ai_launch_origin: None,
        shell_tool: None,
        prompt_state: None,
        env_window_id: None,
        env_envelope_id: None,
        image_state: None,
        program_resume: crate::program_resume::ProgramResumeState::default(),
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
            session_id: SessionId::new(),
            workspace_id: WorkspaceId::new(),
            child_pid: std::process::id(),
            child_identity: crate::child_identity::read_child_identity(std::process::id()),
            cols: 80,
            rows: 24,
            cell_width: 1,
            cell_height: 1,
            snapshot: Some(dummy_snapshot(80, 24)),
            session_replay: None,
            title: None,
            icon_title: None,
            shell_name: String::from("zsh"),
            task_label: None,
            codex_task_label: None,
            cwd: None,
            cwd_reported: None,
            context: Some(SessionContext {
                remote: true,
                host: Some(String::from("builder")),
                tmux_session: Some(String::from("editor")),
            }),
            ai_state: None,
            ai_provider_hint: None,
            ai_launch_origin: None,
            shell_tool: None,
            prompt_state: None,
            env_window_id: None,
            env_envelope_id: None,
            image_state: None,
            program_resume: crate::program_resume::ProgramResumeState::default(),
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

    let sm = SessionManager::restore_from_handoff(&state, masters, 100).unwrap();

    let pending = sm.pending_session_ids().await;
    assert_eq!(pending.len(), 1, "restored session should be pending");
    assert_eq!(pending[0].0, expected_id);

    let restored = sm.take_session(expected_id).await.unwrap();
    assert_eq!(restored.shell_name, "zsh");
    assert_eq!(restored.title.as_deref(), Some("window"));
    assert_eq!(restored.icon_title.as_deref(), Some("icon"));
    assert_eq!(
        restored.context.as_ref().and_then(|context| context.host.as_deref()),
        Some("builder")
    );
}

#[tokio::test]
async fn activate_moves_sessions_to_live_registry() {
    let (state, masters, _slaves) = make_handoff_state(2);
    let expected_ids: Vec<SessionId> = state.sessions.iter().map(|s| s.session_id).collect();

    let sm = Arc::new(SessionManager::restore_from_handoff(&state, masters, 100).unwrap());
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

    let sm = Arc::new(SessionManager::restore_from_handoff(&state, masters, 100).unwrap());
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
    let sm = Arc::new(SessionManager::restore_from_handoff(&decoded, masters, 100).unwrap());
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
async fn v4_legacy_handoff_snapshot_is_restored_durably() {
    // v4 compat path: the sender populated `snapshot` (legacy), not
    // `session_replay`. On first attach we feed the snapshot through
    // AnsiProcessor into the Term, then every attach sees the same content.
    let (state, masters, _slaves) = make_handoff_state(1);
    let session_id = state.sessions[0].session_id;

    let sm = Arc::new(SessionManager::restore_from_handoff(&state, masters, 100).unwrap());
    let wm = Arc::new(RwLock::new(WorkspaceManager::new(vec![])));
    let registry = ipc_server::new_live_session_registry();

    let shares = ipc_server::new_window_shares();
    let git_ref_watcher = Arc::new(GitRefWatcherControl::new(false));
    ipc_server::activate_pending_sessions(&sm, &wm, &registry, &shares, &git_ref_watcher).await;
    wait_registry_count(&registry, 1).await;

    // The legacy handoff snapshot had alt_screen=true and cursor_visible=false.
    // A blank Term would have alt_screen=false and cursor_visible=true.
    {
        let live = registry.read().await;
        let session = live.get(&session_id).unwrap();
        assert!(
            session.handoff_snapshot.is_some(),
            "v4 handoff snapshot should be stored in LiveSession pending first attach"
        );
    }

    // Simulate what handle_attach_sessions does: take_session_replay.
    let (term, term_commit) = {
        let live = registry.read().await;
        let session = live.get(&session_id).unwrap();
        (Arc::clone(&session.term), Arc::clone(&session.term_commit))
    };
    let (first, _) =
        crate::attach_flow::take_session_replay(session_id, &term, &term_commit, &registry)
            .await
            .expect("first take_session_replay");
    assert!(first.alt_screen, "first attach should see legacy snapshot (alt_screen=true)");
    assert!(
        !first.cursor_visible,
        "first attach should see legacy snapshot (cursor_visible=false)"
    );

    // Second attach MUST see the same content — the snapshot was fed into
    // the Term durably. This is the regression guard against the
    // pre-v5 "first-attach-only" bug.
    let (second, _) =
        crate::attach_flow::take_session_replay(session_id, &term, &term_commit, &registry)
            .await
            .expect("second take_session_replay");
    assert!(
        second.alt_screen,
        "second attach must see the durably-restored Term (alt_screen=true)"
    );
    assert!(
        !second.cursor_visible,
        "second attach must see the durably-restored Term (cursor_visible=false)"
    );
}

#[tokio::test]
async fn restore_from_handoff_v5_replay_populates_term_durably() {
    // Source Term with identifiable pre-handoff content.
    let src = term_with_bytes(b"pre-handoff-scrollback\r\nline two\r\n", 80, 24);
    let src_snap = snapshot_term(&src);

    let (state, masters, _slaves) = make_v5_state(&src);
    let session_id = state.sessions[0].session_id;

    let sm = SessionManager::restore_from_handoff(&state, masters, 100).unwrap();

    // v5 path must NOT store a handoff_snapshot — the Term carries state.
    let restored = sm.take_session(session_id).await.expect("restored session");
    assert!(
        restored.handoff_snapshot.is_none(),
        "v5 replay restore must leave handoff_snapshot None; the Term owns the state"
    );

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

    let sm = SessionManager::restore_from_handoff(&state, masters, 100).unwrap();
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
        let manager = SessionManager::restore_from_handoff(&decoded, masters, 100).unwrap();
        let restored = manager.take_session(id).await.unwrap();
        assert_eq!(restored.cwd.as_deref(), Some(std::path::Path::new("/work/nested")));
        assert_eq!(restored.cwd_reported, reported.unwrap_or(true));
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
        let manager = SessionManager::restore_from_handoff(&restored, masters, 100).unwrap();
        assert_eq!(manager.take_session(session_id).await.unwrap().ai_launch_origin, origin);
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
