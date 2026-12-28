//! Golden bytes for the hot-reload handoff wire.
//!
//! [`HandoffState`] is the transitive closure of a couple of dozen types that
//! other modules own and edit freely: protocol trees and transfer results, AI
//! state, CI windows, image replay records, paused framer state. The wire is
//! named `MessagePack`, so every struct key and enum variant name in that
//! closure is part of the upgrade contract. The round-trip tests in
//! `handoff_tests` encode and decode with the same build, so a rename moves
//! sender and receiver together and they stay green.
//!
//! These tests decode bytes that were written once and committed.
//!
//! # The rule
//!
//! * There is one fixture per handoff version, at
//!   `tests/fixtures/handoff/v<N>.msgpack`. Fixtures are appended when
//!   [`HANDOFF_VERSION`] is bumped and are **never regenerated**: the
//!   generator refuses to overwrite one.
//! * A fixture that stops decoding, or decodes but loses a key or value, is a
//!   wire break. A running older server sends exactly those bytes, so the fix
//!   is a compat shim (`#[serde(alias)]`, `#[serde(default)]`, a custom
//!   deserializer) or a version bump that refuses the old sender before it is
//!   acknowledged. Replacing the fixture is never the fix.
//! * Purely additive changes — a new `#[serde(default)]` field, a new enum
//!   variant an old sender cannot emit — leave every fixture passing.
//! * Ceasing to accept an old version is a decision as well: record it by
//!   narrowing the gate assertion for that version, and keep its fixture.
//!
//! `v8.msgpack` was written by the tree that introduced these tests, not by
//! the first build that spoke v8. It pins the encoding from that point on;
//! payloads of earlier releases can only be produced by building those tags.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use alacritty_terminal::Term;
use alacritty_terminal::grid::Dimensions;
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::mpsc;
use vte::ansi::Processor as AnsiProcessor;

use scribe_common::ai_state::{AiProcessState, AiProvider, AiState};
use scribe_common::ids::{SessionId, WindowId, WorkspaceId};
use scribe_common::protocol::{
    CiRunConclusion, CiRunState, CiRunStatus, CiWorkflowRun, CiWorkflowStatus, LayoutDirection,
    PaneTreeNode, SessionContext, SessionPromptState, ShellTool, WorkspaceMoveOperation,
    WorkspaceMoveRefusal, WorkspaceMoveResult, WorkspaceTransferRefusal, WorkspaceTransferResult,
    WorkspaceTreeEdge, WorkspaceTreeNode,
};
use scribe_common::screen::{
    CellFlags, CursorStyle, DecPrivateMode, ScreenCell, ScreenColor, ScreenSnapshot, UnderlineStyle,
};
use scribe_common::screen_replay::{
    SessionReplay, build_session_replay, decompress_session_replay,
};
use scribe_common::terminal_images::{TerminalImageReplayMessage, TerminalScreenKind};
use scribe_pty::event_listener::{ScribeEventListener, SessionEvent};

use crate::github_ci::HandoffCiWindow;
use crate::handoff::{
    HANDOFF_VERSION, HandoffSession, HandoffState, HandoffWindowState, HandoffWorkspace,
    handoff_state_version, handoff_version_accepted,
};
use crate::session_manager::{build_term_config, snapshot_term};
use crate::terminal_image_handoff::SessionImageHandoff;
use crate::terminal_image_state::{
    PtyTerminalImageState, TerminalImageProcessPolicy, feed_terminal_image_result_observed,
};
use crate::workspace_transfer::{TransferLedgerEntry, WorkspaceMoveRequest};

/// Every committed payload, oldest first. Append a row when a fixture is
/// added; never edit or remove one.
const GOLDEN_PAYLOADS: &[(u32, &[u8])] =
    &[(8, include_bytes!("../tests/fixtures/handoff/v8.msgpack"))];

fn fixture_path(version: u32) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/handoff")
        .join(format!("v{version}.msgpack"))
}

// ── Deterministic fixture state ─────────────────────────────────

/// A fixed UUID: `kind` separates the id spaces, `n` numbers within one.
fn fixed_uuid(kind: u8, n: u8) -> String {
    format!("00000000-0000-4000-8000-{kind:02x}00000000{n:02x}")
}

fn sid(n: u8) -> SessionId {
    fixed_uuid(0x51, n).parse().expect("fixed session id")
}

fn wsid(n: u8) -> WorkspaceId {
    fixed_uuid(0x77, n).parse().expect("fixed workspace id")
}

fn winid(n: u8) -> WindowId {
    fixed_uuid(0x10, n).parse().expect("fixed window id")
}

/// Which image state a fixture session carries. Between them the scenes put
/// the paused framer in each of its three states.
#[derive(Clone, Copy)]
enum ImageScene {
    /// Two committed images, a chunked transfer mid-accumulation, and reads
    /// paused inside an unterminated APC.
    MidApcWithPendingTransfer,
    /// One image on the alternate screen, paused inside a DCS header that has
    /// not yet been recognised as Sixel.
    MidDcsOnAltScreen,
    /// Image support on, nothing drawn, framer in ground.
    Empty,
    /// No image state at all: the key is omitted from the payload.
    Absent,
}

struct SessionVariant {
    n: u8,
    workspace: u8,
    provider: AiProvider,
    state: AiState,
    cursor: CursorStyle,
    images: ImageScene,
}

/// Six fully populated sessions: every `AiState`, `AiProvider`, `CursorStyle`
/// and framer state appears at least once.
fn session_variants() -> Vec<SessionVariant> {
    let rows = [
        (
            AiProvider::Pi,
            AiState::WaitingForBackground,
            CursorStyle::Block,
            ImageScene::MidApcWithPendingTransfer,
        ),
        (
            AiProvider::ClaudeCode,
            AiState::Processing,
            CursorStyle::Beam,
            ImageScene::MidDcsOnAltScreen,
        ),
        (
            AiProvider::CodexCode,
            AiState::PermissionPrompt,
            CursorStyle::Underline,
            ImageScene::Empty,
        ),
        (AiProvider::System, AiState::Error, CursorStyle::HollowBlock, ImageScene::Absent),
        (AiProvider::Pi, AiState::IdlePrompt, CursorStyle::Block, ImageScene::Absent),
        (AiProvider::ClaudeCode, AiState::WaitingForInput, CursorStyle::Beam, ImageScene::Absent),
    ];
    (1_u8..)
        .zip(rows)
        .map(|(n, (provider, state, cursor, images))| SessionVariant {
            n,
            workspace: if n <= 3 { 1 } else { 2 },
            provider,
            state,
            cursor,
            images,
        })
        .collect()
}

/// A 5x2 grid reading `gold!` over `en`, with one scrollback row, every
/// underline style, every colour form and every DEC private mode.
fn golden_snapshot(cursor_style: CursorStyle, alt_screen: bool) -> ScreenSnapshot {
    let underlines = [
        UnderlineStyle::Single,
        UnderlineStyle::Double,
        UnderlineStyle::Curly,
        UnderlineStyle::Dotted,
        UnderlineStyle::Dashed,
    ];
    let colors = [
        ScreenColor::Named(256),
        ScreenColor::Indexed(42),
        ScreenColor::Rgb { r: 1, g: 2, b: 3 },
        ScreenColor::Named(1),
        ScreenColor::Indexed(200),
    ];
    let plain = |c| ScreenCell {
        c,
        fg: ScreenColor::Named(256),
        bg: ScreenColor::Named(257),
        flags: CellFlags::default(),
    };
    let mut cells: Vec<ScreenCell> = "gold!"
        .chars()
        .zip(underlines)
        .zip(colors)
        .map(|((c, underline), fg)| {
            let mut cell = plain(c);
            cell.fg = fg;
            cell.flags.set_bold(true);
            cell.flags.set_underline(true);
            cell.flags.set_underline_style(underline);
            cell
        })
        .collect();
    let mut second_row: Vec<ScreenCell> = "en   ".chars().map(plain).collect();
    second_row[0].flags.set_italic(true);
    second_row[0].flags.set_dim(true);
    second_row[1].flags.set_strikethrough(true);
    second_row[1].flags.set_inverse(true);
    cells.extend(second_row);

    ScreenSnapshot {
        cells,
        cols: 5,
        rows: 2,
        cursor_col: 2,
        cursor_row: 1,
        cursor_style,
        cursor_visible: true,
        alt_screen,
        active_dec_modes: vec![
            DecPrivateMode::MouseReportClick,
            DecPrivateMode::MouseButtonEvent,
            DecPrivateMode::MouseAnyMotion,
            DecPrivateMode::SgrMouse,
            DecPrivateMode::Utf8Mouse,
            DecPrivateMode::AlternateScroll,
            DecPrivateMode::BracketedPaste,
            DecPrivateMode::FocusEvent,
            DecPrivateMode::AppCursor,
            DecPrivateMode::AppKeypad,
        ],
        scrollback: "older".chars().map(plain).collect(),
        scrollback_rows: 1,
    }
}

/// A session with every optional field present.
fn populated_session(variant: &SessionVariant) -> HandoffSession {
    let n = variant.n;
    let odd = n % 2 == 1;
    let snapshot = golden_snapshot(variant.cursor, !odd);
    HandoffSession {
        session_id: sid(n),
        workspace_id: wsid(variant.workspace),
        child_pid: 4000 + u32::from(n),
        child_identity: Some(987_654_000 + u64::from(n)),
        cols: snapshot.cols,
        rows: snapshot.rows,
        cell_width: 9,
        cell_height: 18,
        session_replay: Some(Arc::new(build_session_replay(&snapshot).expect("fixture replay"))),
        snapshot: Some(snapshot),
        title: Some(format!("title {n}")),
        icon_title: Some(format!("icon {n}")),
        shell_name: String::from("zsh"),
        task_label: Some(format!("task {n}")),
        codex_task_label: Some(format!("codex task {n}")),
        cwd: Some(PathBuf::from(format!("/home/dev/project-{n}"))),
        cwd_reported: Some(odd),
        context: Some(SessionContext {
            remote: odd,
            host: Some(format!("host-{n}")),
            tmux_session: Some(format!("tmux-{n}")),
        }),
        ai_state: Some(AiProcessState {
            provider: variant.provider,
            state: variant.state.clone(),
            tool: Some(String::from("Bash")),
            agent: Some(String::from("reviewer")),
            model: Some(String::from("model-x")),
            context: Some(40 + n),
            conversation_id: Some(format!("conversation-{n}")),
        }),
        ai_provider_hint: Some(variant.provider),
        ai_launch_origin: Some(odd),
        shell_tool: Some(ShellTool::Pi),
        prompt_state: Some(SessionPromptState {
            prompt_count: u32::from(n),
            first_prompt: Some(format!("first prompt {n}")),
            latest_prompt: Some(format!("latest prompt {n}")),
            latest_prompt_at: Some(1_700_000_000 + u64::from(n)),
            latest_prompt_finished_at: Some(1_700_000_060 + u64::from(n)),
        }),
        env_window_id: Some(winid(1)),
        env_envelope_id: Some(fixed_uuid(0xe0, n)),
        image_state: image_scene(variant.images),
        program_resume: crate::program_resume::ProgramResumeState::new(
            Some(format!("golden-resume-token-{n}")),
            Some(scribe_common::protocol::ResumeProgram {
                argv: vec![String::from("pi"), String::from("--session"), format!("session-{n}")],
                cwd: Some(PathBuf::from(format!("/home/dev/project-{n}"))),
            }),
        ),
    }
}

/// A session with every optional field absent.
fn bare_session(n: u8, workspace: u8) -> HandoffSession {
    HandoffSession {
        session_id: sid(n),
        workspace_id: wsid(workspace),
        child_pid: 4000 + u32::from(n),
        child_identity: None,
        cols: 80,
        rows: 24,
        cell_width: 0,
        cell_height: 0,
        snapshot: None,
        session_replay: None,
        title: None,
        icon_title: None,
        shell_name: String::from("sh"),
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
    }
}

// ── Image state, produced by the real ingress ───────────────────

const KITTY_RGB_PIXEL: &[u8] = b"\x1b_Ga=T,f=24,s=1,v=1,i=1;/wAA\x1b\\";
const SIXEL_PIXEL: &[u8] = b"\x1bP0;0;0q#0;2;100;0;0#0~\x1b\\";
const KITTY_CHUNK_ONE_OF_TWO: &[u8] = b"\x1b_Ga=T,f=32,s=1,v=1,i=2,o=z,m=1;eJz7z8DQ\x1b\\";
const KITTY_UNTERMINATED_CHUNK: &[u8] = b"\x1b_Gm=0;AAAE";
const ENTER_ALT_SCREEN: &[u8] = b"\x1b[?1049h";
const UNFINISHED_DCS_HEADER: &[u8] = b"\x1bP0;0";

struct ProbeGrid;

impl Dimensions for ProbeGrid {
    fn total_lines(&self) -> usize {
        10
    }
    fn screen_lines(&self) -> usize {
        10
    }
    fn columns(&self) -> usize {
        40
    }
}

/// The server's image seam plus the real terminal that observes it. The
/// paused framer's state is private to `scribe-pty`, so a scene can only be
/// produced by driving reads through the production ingress.
struct ImageProbe {
    images: PtyTerminalImageState,
    term: Term<ScribeEventListener>,
    processor: AnsiProcessor,
    _events: mpsc::UnboundedReceiver<SessionEvent>,
}

impl ImageProbe {
    fn new() -> Self {
        let (tx, events) = mpsc::unbounded_channel();
        let term =
            Term::new(build_term_config(32), &ProbeGrid, ScribeEventListener::new(sid(0), tx));
        let images = PtyTerminalImageState::new(TerminalImageProcessPolicy::v1());
        images.grid_observer().set_cell_size(8, 16);
        Self { images, term, processor: AnsiProcessor::new(), _events: events }
    }

    /// One PTY read: frame, feed the terminal, commit, publish.
    fn read(&mut self, bytes: &[u8]) {
        let mut framed = self.images.process_bytes(bytes);
        feed_terminal_image_result_observed(
            &mut self.images,
            &mut self.term,
            &mut self.processor,
            bytes,
            &mut framed,
        );
        let commit = framed.expect("fixture bytes frame cleanly");
        self.images.commit_and_publish(&commit, &mut |_| None).expect("fixture read commits");
    }

    /// Export exactly as the handoff sender does, pixels included.
    fn export(&self) -> SessionImageHandoff {
        self.images.export_handoff(&mut |definition| self.images.canonical_rgba(definition)).state
    }
}

fn image_scene(scene: ImageScene) -> Option<SessionImageHandoff> {
    let reads: &[&[u8]] = match scene {
        ImageScene::Absent => return None,
        ImageScene::Empty => &[],
        ImageScene::MidApcWithPendingTransfer => {
            &[KITTY_RGB_PIXEL, SIXEL_PIXEL, KITTY_CHUNK_ONE_OF_TWO, KITTY_UNTERMINATED_CHUNK]
        }
        ImageScene::MidDcsOnAltScreen => {
            &[ENTER_ALT_SCREEN, KITTY_RGB_PIXEL, UNFINISHED_DCS_HEADER]
        }
    };
    let mut probe = ImageProbe::new();
    for read in reads {
        probe.read(read);
    }
    Some(probe.export())
}

// ── Workspaces, windows, CI windows, ledger ─────────────────────

fn golden_tree(direction: LayoutDirection, ratio: f32) -> WorkspaceTreeNode {
    let split_tab = PaneTreeNode::Split {
        direction: LayoutDirection::Vertical,
        ratio: 0.25,
        first: Box::new(PaneTreeNode::Leaf { session_id: sid(1) }),
        second: Box::new(PaneTreeNode::Leaf { session_id: sid(2) }),
    };
    WorkspaceTreeNode::Split {
        direction,
        ratio,
        first: Box::new(WorkspaceTreeNode::Leaf {
            workspace_id: wsid(1),
            session_ids: vec![sid(1), sid(3)],
            pane_trees: vec![Some(split_tab), None],
            active_tab_index: 1,
        }),
        second: Box::new(WorkspaceTreeNode::Leaf {
            workspace_id: wsid(2),
            session_ids: vec![sid(4), sid(5), sid(6)],
            pane_trees: Vec::new(),
            active_tab_index: 2,
        }),
    }
}

fn golden_workspaces() -> Vec<HandoffWorkspace> {
    vec![
        HandoffWorkspace {
            id: wsid(1),
            name: Some(String::from("scribe")),
            accent_color: String::from("#a78bfa"),
            session_ids: vec![sid(1), sid(2), sid(3)],
            split_direction: Some(LayoutDirection::Horizontal),
            project_root: Some(PathBuf::from("/home/dev/scribe")),
        },
        HandoffWorkspace {
            id: wsid(2),
            name: Some(String::from("notes")),
            accent_color: String::from("#38bdf8"),
            session_ids: vec![sid(4), sid(5), sid(6)],
            split_direction: Some(LayoutDirection::Vertical),
            project_root: Some(PathBuf::from("/home/dev/notes")),
        },
        HandoffWorkspace {
            id: wsid(3),
            name: None,
            accent_color: String::from("#6ee7b7"),
            session_ids: vec![sid(7)],
            split_direction: None,
            project_root: None,
        },
    ]
}

fn golden_windows() -> Vec<HandoffWindowState> {
    vec![
        HandoffWindowState {
            window_id: winid(1),
            recovering_orphans: false,
            session_ids: (1..=6).map(sid).collect(),
            workspace_tree: Some(golden_tree(LayoutDirection::Vertical, 0.75)),
        },
        HandoffWindowState {
            window_id: winid(2),
            recovering_orphans: false,
            session_ids: vec![sid(7)],
            workspace_tree: Some(WorkspaceTreeNode::Leaf {
                workspace_id: wsid(3),
                session_ids: vec![sid(7)],
                pane_trees: Vec::new(),
                active_tab_index: 0,
            }),
        },
        HandoffWindowState {
            window_id: winid(3),
            session_ids: Vec::new(),
            workspace_tree: None,
            recovering_orphans: false,
        },
    ]
}

/// `HandoffCiWindow` keeps its fields private, so the fixture writes the same
/// named map and decodes it into the real type.
#[derive(Serialize)]
struct CiWindowWire {
    repository: CiRepositoryWire,
    roots: Vec<PathBuf>,
    head_sha: String,
    discovery_remaining_secs: Option<u64>,
    generation_baseline: Option<u64>,
    dismissed_roots: Vec<PathBuf>,
    last_state: Option<CiRunState>,
}

#[derive(Serialize)]
struct CiRepositoryWire {
    owner: String,
    name: String,
}

fn ci_window(wire: &CiWindowWire) -> HandoffCiWindow {
    let bytes = rmp_serde::to_vec_named(wire).expect("encode CI window");
    rmp_serde::from_slice(&bytes).expect("the CI window shape matches HandoffCiWindow")
}

fn ci_run_state(n: u8, rollup: CiRunStatus, conclusion: CiRunConclusion) -> CiRunState {
    let run = |run_id, name: &str, status, outcome| CiWorkflowRun {
        run_id,
        name: name.to_owned(),
        status,
        conclusion: outcome,
        started_at_epoch_secs: Some(1_700_000_100),
        updated_at_epoch_secs: Some(1_700_000_200),
    };
    CiRunState {
        repository: format!("scribe-dev/repo-{n}"),
        head_sha: format!("{n:040x}"),
        branch: format!("feature/{n}"),
        workflows: vec![
            run(1, "queued", CiWorkflowStatus::Queued, None),
            run(2, "running", CiWorkflowStatus::InProgress, None),
            run(3, "done", CiWorkflowStatus::Completed, Some(conclusion)),
        ],
        rollup,
        observed_at_epoch_secs: Some(1_700_000_300),
        replay: n.is_multiple_of(2),
        stale: n % 2 == 1,
    }
}

/// One window per rollup status, plus one that has never seen a run.
fn golden_ci_windows() -> Vec<HandoffCiWindow> {
    let rows = [
        (CiRunStatus::Queued, CiRunConclusion::Success),
        (CiRunStatus::Running, CiRunConclusion::Failure),
        (CiRunStatus::Success, CiRunConclusion::Cancelled),
        (CiRunStatus::Failure, CiRunConclusion::Failure),
        (CiRunStatus::Cancelled, CiRunConclusion::Cancelled),
    ];
    let mut windows: Vec<HandoffCiWindow> = (1_u8..)
        .zip(rows)
        .map(|(n, (rollup, conclusion))| {
            ci_window(&CiWindowWire {
                repository: CiRepositoryWire {
                    owner: String::from("scribe-dev"),
                    name: format!("repo-{n}"),
                },
                roots: vec![PathBuf::from(format!("/home/dev/repo-{n}"))],
                head_sha: format!("{n:040x}"),
                discovery_remaining_secs: Some(30 + u64::from(n)),
                generation_baseline: Some(u64::from(n)),
                dismissed_roots: vec![PathBuf::from(format!("/home/dev/repo-{n}/dismissed"))],
                last_state: Some(ci_run_state(n, rollup, conclusion)),
            })
        })
        .collect();
    windows.push(ci_window(&CiWindowWire {
        repository: CiRepositoryWire {
            owner: String::from("scribe-dev"),
            name: String::from("bare"),
        },
        roots: Vec::new(),
        head_sha: String::from("0000000000000000000000000000000000000000"),
        discovery_remaining_secs: None,
        generation_baseline: None,
        dismissed_roots: Vec::new(),
        last_state: None,
    }));
    windows
}

/// Every transfer and move outcome, refusal and operation the ledger can hold.
fn golden_ledger() -> Vec<TransferLedgerEntry> {
    use WorkspaceMoveRefusal as M;
    use WorkspaceTransferRefusal as T;

    let transfer_refusals = [
        T::UnknownWorkspace,
        T::NotWorkspaceOwner,
        T::NoWindowControl,
        T::CapabilityAbsent,
        T::SoleWorkspace,
        T::TargetWindowIdCollision,
        T::HandoffInProgress,
        T::EnvironmentRebindFailed,
    ];
    let operations = [
        WorkspaceMoveOperation::InsertAtEdge { edge: WorkspaceTreeEdge::Left },
        WorkspaceMoveOperation::InsertAtEdge { edge: WorkspaceTreeEdge::Right },
        WorkspaceMoveOperation::InsertAtEdge { edge: WorkspaceTreeEdge::Top },
        WorkspaceMoveOperation::InsertAtEdge { edge: WorkspaceTreeEdge::Bottom },
        WorkspaceMoveOperation::Swap,
        WorkspaceMoveOperation::MoveTab { tab_session_id: sid(1), target_index: 2 },
    ];
    let move_refusals = [
        M::UnknownWorkspace,
        M::NotWorkspaceOwner,
        M::SoleWorkspace,
        M::TargetWindowUnavailable,
        M::TargetWorkspaceUnavailable,
        M::NoSourceWindowControl,
        M::NoTargetWindowControl,
        M::CapabilityAbsent,
        M::HandoffInProgress,
        M::EnvironmentRebindFailed,
    ];

    let mut ledger = vec![TransferLedgerEntry::Transfer {
        transfer_id: 1,
        result: WorkspaceTransferResult::Transferred,
    }];
    ledger.extend((2_u64..).zip(transfer_refusals).map(|(transfer_id, reason)| {
        TransferLedgerEntry::Transfer {
            transfer_id,
            result: WorkspaceTransferResult::Refused { reason },
        }
    }));
    ledger.extend((100_u64..).zip(operations).map(|(move_id, operation)| {
        TransferLedgerEntry::Move {
            move_id,
            result: WorkspaceMoveResult::Moved,
            source_closed: move_id.is_multiple_of(2),
            request: Some(WorkspaceMoveRequest {
                source_window: winid(1),
                workspace_id: wsid(1),
                target_window: winid(2),
                target_workspace_id: wsid(3),
                operation,
            }),
        }
    }));
    // Recorded by a server that predates `request`: replayed by id alone.
    ledger.extend((200_u64..).zip(move_refusals).map(|(move_id, reason)| {
        TransferLedgerEntry::Move {
            move_id,
            result: WorkspaceMoveResult::Refused { reason },
            source_closed: false,
            request: None,
        }
    }));
    ledger
}

/// The state every fixture is written from: fixed ids, six sessions with
/// every `Option` present, one with every `Option` absent.
fn golden_state() -> HandoffState {
    let mut sessions: Vec<HandoffSession> =
        session_variants().iter().map(populated_session).collect();
    sessions.push(bare_session(7, 3));
    HandoffState {
        version: handoff_state_version(&sessions),
        sessions,
        workspaces: golden_workspaces(),
        workspace_tree: Some(golden_tree(LayoutDirection::Horizontal, 0.5)),
        windows: golden_windows(),
        ci_windows: golden_ci_windows(),
        transfer_ledger: golden_ledger(),
    }
}

// ── Generic wire value: what a payload says, type by type ───────

/// A decoded `MessagePack` value with no Rust type attached, so a payload can
/// be compared key by key with what the current types write back.
#[derive(Clone, Debug, PartialEq)]
enum Wire {
    Nil,
    Bool(bool),
    Int(i128),
    Float(f64),
    Str(String),
    Bin(Vec<u8>),
    Seq(Vec<Wire>),
    Map(Vec<(Wire, Wire)>),
}

impl<'de> Deserialize<'de> for Wire {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(WireVisitor)
    }
}

struct WireVisitor;

impl<'de> Visitor<'de> for WireVisitor {
    type Value = Wire;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any MessagePack value")
    }
    fn visit_bool<E>(self, value: bool) -> Result<Wire, E> {
        Ok(Wire::Bool(value))
    }
    fn visit_i64<E>(self, value: i64) -> Result<Wire, E> {
        Ok(Wire::Int(i128::from(value)))
    }
    fn visit_u64<E>(self, value: u64) -> Result<Wire, E> {
        Ok(Wire::Int(i128::from(value)))
    }
    fn visit_f64<E>(self, value: f64) -> Result<Wire, E> {
        Ok(Wire::Float(value))
    }
    fn visit_str<E>(self, value: &str) -> Result<Wire, E> {
        Ok(Wire::Str(value.to_owned()))
    }
    fn visit_bytes<E>(self, value: &[u8]) -> Result<Wire, E> {
        Ok(Wire::Bin(value.to_vec()))
    }
    fn visit_unit<E>(self) -> Result<Wire, E> {
        Ok(Wire::Nil)
    }
    fn visit_none<E>(self) -> Result<Wire, E> {
        Ok(Wire::Nil)
    }
    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Wire, D::Error> {
        Wire::deserialize(deserializer)
    }
    fn visit_newtype_struct<D: Deserializer<'de>>(self, inner: D) -> Result<Wire, D::Error> {
        Wire::deserialize(inner)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Wire, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(Wire::Seq(items))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Wire, A::Error> {
        let mut entries = Vec::new();
        while let Some(entry) = map.next_entry()? {
            entries.push(entry);
        }
        Ok(Wire::Map(entries))
    }
}

fn wire(bytes: &[u8]) -> Wire {
    rmp_serde::from_slice(bytes).expect("a MessagePack payload")
}

/// Record every place `sent` holds something `kept` does not reproduce.
///
/// A key `kept` adds is fine — that is an additive field. A key or value it
/// loses is data an old sender shipped and the current types dropped, which a
/// plain "it decodes" check cannot see because almost every handoff field is
/// `#[serde(default)]`. A `nil` that is no longer written is not a loss.
fn collect_lost(sent: &Wire, kept: &Wire, path: &str, lost: &mut Vec<String>) {
    match (sent, kept) {
        (Wire::Map(sent), Wire::Map(kept)) => {
            for (key, value) in sent {
                let child = match key {
                    Wire::Str(name) => format!("{path}.{name}"),
                    other => format!("{path}.{other:?}"),
                };
                match kept.iter().find(|(kept_key, _)| kept_key == key) {
                    Some((_, kept_value)) => collect_lost(value, kept_value, &child, lost),
                    None if *value == Wire::Nil => {}
                    None => lost.push(format!("{child}: key is no longer read")),
                }
            }
        }
        (Wire::Seq(sent), Wire::Seq(kept)) if sent.len() == kept.len() => {
            for (index, (sent_item, kept_item)) in sent.iter().zip(kept).enumerate() {
                collect_lost(sent_item, kept_item, &format!("{path}[{index}]"), lost);
            }
        }
        _ if sent == kept => {}
        _ => lost.push(format!("{path}: sent {sent:?}, kept {kept:?}")),
    }
}

/// What decoding `payload` into the current types and writing it back loses.
fn lost_by_current_types(payload: &[u8], decoded: &HandoffState) -> Vec<String> {
    let rewritten = rmp_serde::to_vec_named(decoded).expect("re-encode the decoded state");
    let mut lost = Vec::new();
    collect_lost(&wire(payload), &wire(&rewritten), "state", &mut lost);
    lost
}

// ── Tests ───────────────────────────────────────────────────────

/// Feed a replay into a fresh terminal and read back its first visible row.
fn first_row_after_replay(replay: &SessionReplay) -> String {
    struct Grid(usize, usize);
    impl Dimensions for Grid {
        fn total_lines(&self) -> usize {
            self.1
        }
        fn screen_lines(&self) -> usize {
            self.1
        }
        fn columns(&self) -> usize {
            self.0
        }
    }
    let ansi = decompress_session_replay(replay).expect("the committed replay still inflates");
    let (tx, _events) = mpsc::unbounded_channel();
    let grid = Grid(usize::from(replay.cols), usize::from(replay.rows));
    let mut term = Term::new(build_term_config(100), &grid, ScribeEventListener::new(sid(0), tx));
    let mut processor: AnsiProcessor = AnsiProcessor::new();
    processor.advance(&mut term, &ansi);
    snapshot_term(&term).cells.iter().take(usize::from(replay.cols)).map(|cell| cell.c).collect()
}

/// Write the fixture for the current [`HANDOFF_VERSION`]. Run once, by hand,
/// in the change that bumps the version, then add its row to
/// [`GOLDEN_PAYLOADS`]:
///
/// `cargo test -p scribe-server --lib -- --ignored write_the_golden_payload`
#[ignore = "writes a new golden fixture; run by hand once per HANDOFF_VERSION bump"]
#[test]
fn write_the_golden_payload_for_the_current_handoff_version() {
    let path = fixture_path(HANDOFF_VERSION);
    assert!(
        !path.exists(),
        "{} is already committed; golden payloads are never regenerated",
        path.display()
    );
    let state = golden_state();
    assert_eq!(
        state.version, HANDOFF_VERSION,
        "the fixture state must need the newest version; extend golden_state() to carry \
         whatever the bump was for"
    );
    let bytes = rmp_serde::to_vec_named(&state).expect("encode the golden state");
    std::fs::create_dir_all(path.parent().expect("fixture dir")).expect("create fixture dir");
    std::fs::write(&path, bytes).expect("write the golden payload");
}

// @lat: [[lat.md/test#Test Harness#Server handoff#Golden payloads still decode]]
#[test]
fn golden_handoff_payloads_still_decode_without_losing_anything() {
    assert!(
        GOLDEN_PAYLOADS.iter().any(|(version, _)| *version == HANDOFF_VERSION),
        "HANDOFF_VERSION {HANDOFF_VERSION} has no golden payload: run the ignored generator \
         in this module and add the new file to GOLDEN_PAYLOADS"
    );
    for &(version, payload) in GOLDEN_PAYLOADS {
        let state: HandoffState = rmp_serde::from_slice(payload).unwrap_or_else(|error| {
            panic!(
                "the v{version} golden payload no longer decodes — a wire break that needs a \
                 compat shim or a version bump, not a new fixture: {error}"
            )
        });
        assert_eq!(state.version, version);
        assert!(
            handoff_version_accepted(state.version, HANDOFF_VERSION),
            "a v{version} sender must still be accepted by a v{HANDOFF_VERSION} receiver"
        );
        let lost = lost_by_current_types(payload, &state);
        assert!(
            lost.is_empty(),
            "the v{version} golden payload decodes but the current types drop part of it:\n{}",
            lost.join("\n")
        );
    }
}

/// The v8 fixture, decoded by the current types.
fn decoded_v8() -> HandoffState {
    let payload = GOLDEN_PAYLOADS.iter().find(|(version, _)| *version == 8).expect("v8 row").1;
    rmp_serde::from_slice(payload).expect("decode v8")
}

// The landmark tests below compare against literals, never against the
// builder above: the builder grows with each version, the fixtures do not.

// @lat: [[lat.md/test#Test Harness#Server handoff#Golden payloads still decode]]
#[test]
fn v8_golden_sessions_restore_their_landmark_fields() {
    let state = decoded_v8();
    let ids: Vec<SessionId> = state.sessions.iter().map(|session| session.session_id).collect();
    assert_eq!(ids, (1..=7).map(sid).collect::<Vec<_>>());
    let ai_by_session: Vec<Option<(AiProvider, AiState)>> = state
        .sessions
        .iter()
        .map(|session| session.ai_state.as_ref().map(|ai| (ai.provider, ai.state.clone())))
        .collect();
    assert_eq!(
        ai_by_session,
        [
            Some((AiProvider::Pi, AiState::WaitingForBackground)),
            Some((AiProvider::ClaudeCode, AiState::Processing)),
            Some((AiProvider::CodexCode, AiState::PermissionPrompt)),
            Some((AiProvider::System, AiState::Error)),
            Some((AiProvider::Pi, AiState::IdlePrompt)),
            Some((AiProvider::ClaudeCode, AiState::WaitingForInput)),
            None,
        ]
    );

    let first = &state.sessions[0];
    assert_eq!(first.workspace_id, wsid(1));
    assert_eq!((first.child_pid, first.child_identity), (4001, Some(987_654_001)));
    assert_eq!((first.cols, first.rows, first.cell_width, first.cell_height), (5, 2, 9, 18));
    assert_eq!(first.title.as_deref(), Some("title 1"));
    assert_eq!(first.cwd.as_deref(), Some(std::path::Path::new("/home/dev/project-1")));
    assert_eq!((first.cwd_reported, first.ai_launch_origin), (Some(true), Some(true)));
    assert_eq!(first.ai_provider_hint, Some(AiProvider::Pi));
    assert_eq!(first.shell_tool, Some(ShellTool::Pi));
    assert_eq!(first.ai_state.as_ref().and_then(|ai| ai.context), Some(41));
    assert_eq!(
        first.prompt_state.as_ref().and_then(|prompts| prompts.latest_prompt.as_deref()),
        Some("latest prompt 1")
    );
    assert_eq!(first.env_window_id, Some(winid(1)));
    assert_eq!(first.env_envelope_id.as_deref(), Some("00000000-0000-4000-8000-e00000000001"));
    assert_eq!(first.context.as_ref().and_then(|context| context.host.as_deref()), Some("host-1"));
    assert!(first.snapshot.as_ref().is_some_and(|snapshot| snapshot.cells.len() == 10));
    let replay = first.session_replay.as_ref().expect("first session carries a replay");
    assert_eq!(first_row_after_replay(replay), "gold!");

    let bare = &state.sessions[6];
    assert_eq!(bare.shell_name, "sh");
    assert!(bare.session_replay.is_none() && bare.ai_state.is_none() && bare.cwd.is_none());
}

// @lat: [[lat.md/test#Test Harness#Server handoff#Golden payloads still decode]]
#[test]
fn v8_golden_layout_and_ledger_restore_their_landmark_fields() {
    let state = decoded_v8();
    let names: Vec<Option<&str>> =
        state.workspaces.iter().map(|workspace| workspace.name.as_deref()).collect();
    assert_eq!(names, [Some("scribe"), Some("notes"), None]);

    let Some(WorkspaceTreeNode::Split { direction, ratio, first, .. }) = &state.workspace_tree
    else {
        panic!("the legacy tree is a split");
    };
    assert_eq!(*direction, LayoutDirection::Horizontal);
    assert_eq!(ratio.to_bits(), 0.5_f32.to_bits());
    let WorkspaceTreeNode::Leaf { workspace_id, session_ids, pane_trees, active_tab_index } =
        &**first
    else {
        panic!("the first region is a leaf");
    };
    assert_eq!((*workspace_id, *active_tab_index), (wsid(1), 1));
    assert_eq!(session_ids, &[sid(1), sid(3)]);
    assert!(matches!(
        pane_trees.as_slice(),
        [Some(PaneTreeNode::Split { direction: LayoutDirection::Vertical, .. }), None]
    ));

    let windows: Vec<(WindowId, usize, bool)> = state
        .windows
        .iter()
        .map(|window| (window.window_id, window.session_ids.len(), window.workspace_tree.is_some()))
        .collect();
    assert_eq!(windows, [(winid(1), 6, true), (winid(2), 1, true), (winid(3), 0, false)]);
    assert_eq!(state.ci_windows.len(), 6);

    let ledger = &state.transfer_ledger;
    assert_eq!(ledger.len(), 25);
    assert_eq!(
        ledger[8],
        TransferLedgerEntry::Transfer {
            transfer_id: 9,
            result: WorkspaceTransferResult::Refused {
                reason: WorkspaceTransferRefusal::EnvironmentRebindFailed
            },
        }
    );
    assert_eq!(
        ledger[14],
        TransferLedgerEntry::Move {
            move_id: 105,
            result: WorkspaceMoveResult::Moved,
            source_closed: false,
            request: Some(WorkspaceMoveRequest {
                source_window: winid(1),
                workspace_id: wsid(1),
                target_window: winid(2),
                target_workspace_id: wsid(3),
                operation: WorkspaceMoveOperation::MoveTab {
                    tab_session_id: sid(1),
                    target_index: 2
                },
            }),
        }
    );
    assert_eq!(
        ledger[24],
        TransferLedgerEntry::Move {
            move_id: 209,
            result: WorkspaceMoveResult::Refused {
                reason: WorkspaceMoveRefusal::EnvironmentRebindFailed
            },
            source_closed: false,
            request: None,
        }
    );
}

// @lat: [[lat.md/test#Test Harness#Server handoff#Golden payloads still decode]]
#[test]
fn v8_golden_image_state_still_restores_onto_a_fresh_session() {
    let state = decoded_v8();
    let carried: Vec<bool> =
        state.sessions.iter().map(|session| session.image_state.is_some()).collect();
    assert_eq!(carried, [true, true, true, false, false, false, false]);

    // (definitions, placements, active screen, framer partial, transfer pending)
    let expected = [
        (2, 2, TerminalScreenKind::Primary, true, true),
        (1, 1, TerminalScreenKind::Alternate, true, false),
        (0, 0, TerminalScreenKind::Primary, false, false),
    ];
    for (session, (definitions, placements, screen, partial, pending)) in
        state.sessions.iter().zip(expected)
    {
        let images = session.image_state.as_ref().expect("image state");
        assert_eq!(images.active_screen, screen);
        assert_eq!(images.framing.is_partial(), partial);
        assert_eq!(images.pending_kitty.is_some(), pending);
        let declared_pixels: u64 = images
            .records
            .iter()
            .filter_map(|record| match record {
                TerminalImageReplayMessage::Definition { definition, .. } => {
                    Some(definition.rgba_bytes)
                }
                _ => None,
            })
            .sum();

        let mut successor = PtyTerminalImageState::new(TerminalImageProcessPolicy::v1());
        let mut restored_pixels = 0_u64;
        successor
            .restore_handoff(images, &mut |_, rgba| restored_pixels += rgba.len() as u64)
            .expect("the committed image state still restores");
        let restored = successor.state();
        assert_eq!(
            (restored.definition_count, restored.placement_count),
            (definitions, placements)
        );
        assert_eq!(restored_pixels, declared_pixels, "every definition arrives with its pixels");
    }
}

/// The builder has no clock, random id, or map-order dependence: what the
/// generator writes is a function of the source alone.
#[test]
fn golden_state_is_deterministic() {
    let first = rmp_serde::to_vec_named(&golden_state()).expect("encode");
    let second = rmp_serde::to_vec_named(&golden_state()).expect("encode");
    assert_eq!(first, second);
}

/// The loss check is what catches a renamed `#[serde(default)]` field, which
/// still decodes: prove it reports one.
#[test]
fn a_renamed_defaulted_field_is_reported_as_lost() {
    #[derive(Serialize)]
    struct Sent {
        kept: u8,
        renamed_away: Option<u8>,
        dropped_nil: Option<u8>,
    }
    #[derive(Serialize, Deserialize)]
    struct Current {
        kept: u8,
        #[serde(default)]
        renamed: Option<u8>,
        #[serde(default)]
        added: u8,
    }

    let sent = rmp_serde::to_vec_named(&Sent { kept: 1, renamed_away: Some(2), dropped_nil: None })
        .expect("encode");
    let decoded: Current = rmp_serde::from_slice(&sent).expect("the rename still decodes");
    assert_eq!((decoded.kept, decoded.renamed, decoded.added), (1, None, 0));

    let rewritten = rmp_serde::to_vec_named(&decoded).expect("re-encode");
    let mut lost = Vec::new();
    collect_lost(&wire(&sent), &wire(&rewritten), "state", &mut lost);
    assert_eq!(lost, ["state.renamed_away: key is no longer read"]);
}
