//! Cold-restart restore replay for the GPUI client.
//!
//! Ported from the legacy client's `restore_replay.rs` and the
//! `replay_cold_restart` sizing path. Rebuilds a [`WindowLayout`] and its pane
//! metadata from a persisted [`WindowRestoreState`] snapshot, produces the
//! ordered [`ReplayLaunch`] queue that re-creates each saved session, and sizes
//! every pane's terminal grid from the restored geometry *before* the launches
//! are dispatched. The Codex 0x0 exception is preserved: reattaching a Codex
//! session sends a zero-sized [`TerminalSize`] so the server does not pre-size
//! its Ink-rendered PTY. The legacy [`Pane`](crate::) struct has no GPUI
//! equivalent yet, so pane data rides in [`PaneRestore`]; the live-window
//! wiring lands in a later bead of the `gpui-client-rebuild` epic.

use std::collections::{HashMap, VecDeque};
use std::hash::BuildHasher;
use std::path::PathBuf;

use scribe_common::ai_state::AiProvider;
use scribe_common::ids::{SessionId, WindowId, WorkspaceId, new_launch_id};
use scribe_common::protocol::{
    AiLaunchSpec, AiResumeMode, LayoutDirection, PaneTreeNode, ResumeProgram, ShellTool,
    TerminalSize, WorkspaceTreeNode,
};

use crate::layout::{LayoutNode, LayoutTree, PaneId, Rect, SplitDirection};
use crate::prompt_bar::PromptBarData;
use crate::restore_state::{
    LaunchBinding, LaunchKind, LaunchRecord, PaneSnapshot, RESTORE_SCHEMA_VERSION, TabSnapshot,
    WindowRestoreState, WorkspaceLayoutSnapshot, WorkspaceSnapshot,
};
use crate::workspace_layout::{WindowLayout, pane_tree_to_layout_node};

/// Terminal grid dimensions (columns × rows) for a pane.
///
/// The legacy port lived in a retired renderer, on which the GPUI client does
/// not depend, so it is redefined here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridSize {
    pub cols: u16,
    pub rows: u16,
}

/// The command that recreates one restored pane's session.
#[derive(Debug, Clone)]
pub enum ReplayCommand {
    Shell,
    Custom(Vec<String>),
    AiTargeted {
        provider: AiProvider,
        conversation_id: String,
    },
    AiGeneric {
        provider: AiProvider,
    },
    AiFresh {
        provider: AiProvider,
    },
    Tool(ShellTool),
    /// The program's own resume command (OSC 7577), in place of any other.
    Program(ResumeProgram),
}

/// Immutable launch intent sent for one session.
///
/// Exactly one field is ever set: AI launches use `ai_launch`, launch-only
/// tools use `shell_tool`, custom commands use `command`, a program's own
/// resume command uses `resume_program`, and a plain shell leaves all empty.
#[derive(Debug, Clone, Default)]
pub struct SessionLaunchValues {
    pub command: Option<Vec<String>>,
    pub ai_launch: Option<AiLaunchSpec>,
    pub shell_tool: Option<ShellTool>,
    pub resume_program: Option<ResumeProgram>,
}

/// One session to re-create during cold-restart replay.
#[derive(Debug, Clone)]
pub struct ReplayLaunch {
    pub placeholder_session_id: SessionId,
    /// `true` for the root session that creates this restored strip tab;
    /// remaining launches fill panes inside that tab.
    pub is_tab: bool,
    pub workspace_id: WorkspaceId,
    pub pane_id: PaneId,
    pub cwd: Option<PathBuf>,
    pub command: ReplayCommand,
    /// Wire values derived from `command`, keeping structured AI intent intact
    /// through replay dispatch.
    pub session_launch: SessionLaunchValues,
    /// Persisted launch identifier from the restored snapshot. During
    /// cold-restart replay the client forwards this as
    /// `ClientMessage::CreateSession::env_envelope_id` so the server can look
    /// up and apply the persisted environment envelope keyed by this launch id.
    pub launch_id: String,
}

/// Per-pane restore metadata carried alongside the rebuilt layout.
///
/// Stands in for the legacy `Pane` struct — which the display-only GPUI spike
/// does not yet have — holding the launch binding, working directory, prompt
/// history, and the placeholder session id assigned before the server confirms.
#[derive(Debug, Clone)]
pub struct PaneRestore {
    pub session_id: SessionId,
    pub workspace_id: WorkspaceId,
    pub launch_binding: LaunchBinding,
    pub cwd: Option<PathBuf>,
    /// Prompt-bar history for this pane, in the same shape the live `AiChrome`
    /// map keeps it, so the snapshot save path can copy a session's entry
    /// straight in and replay can hand it straight back.
    pub prompts: PromptBarData,
    pub last_conversation_id: Option<String>,
}

/// One saved tab on its way into or out of a snapshot: its pane split, the
/// session that anchors it, and the pane focused inside it.
///
/// Snapshot-only. The live focused pane is the shell's; this records what a
/// snapshot being written will save, or what one being replayed saved.
pub struct TabDraft {
    pub session_id: SessionId,
    pub pane_layout: LayoutTree,
    pub focused_pane: PaneId,
}

/// The tabs of one region, in strip order, and the index of the one shown.
#[derive(Default)]
pub struct RegionDraft {
    pub tabs: Vec<TabDraft>,
    pub active_tab: usize,
}

/// Every region's tabs for one window while a cold-restart snapshot is
/// written or replayed.
///
/// A [`WindowLayout`] holds the regions and no tabs, and the persisted
/// snapshot names panes by launch id, not by [`PaneId`]. This is the form
/// between the two: the live shell lowers its per-tab trees into it to write
/// a snapshot, and a replay builds it from a snapshot for the shell to adopt.
#[derive(Default)]
pub struct TabDrafts {
    regions: HashMap<WorkspaceId, RegionDraft>,
}

impl TabDrafts {
    /// Append a tab to `workspace_id`'s region from a wire pane tree, minting
    /// a fresh [`PaneId`] per leaf, and make it the region's shown tab.
    ///
    /// Returns the `(SessionId, PaneId)` pairs in depth-first order, the
    /// first being the tab's root pane, or `None` for a tree with no leaf.
    pub fn add_tab(
        &mut self,
        workspace_id: WorkspaceId,
        session_id: SessionId,
        pane_tree: &PaneTreeNode,
    ) -> Option<Vec<(SessionId, PaneId)>> {
        let (layout_root, pairs) = pane_tree_to_layout_node(pane_tree);
        let first_pane_id = pairs.first().map(|&(_, pane_id)| pane_id)?;
        let region = self.regions.entry(workspace_id).or_default();
        region.tabs.push(TabDraft {
            session_id,
            pane_layout: LayoutTree::from_root(layout_root, first_pane_id),
            focused_pane: first_pane_id,
        });
        region.active_tab = region.tabs.len().saturating_sub(1);
        Some(pairs)
    }

    /// Mark the tab at `index` as the one `workspace_id`'s region shows.
    /// An index past the region's tabs is ignored.
    pub fn set_active_tab(&mut self, workspace_id: WorkspaceId, index: usize) {
        if let Some(region) = self.regions.get_mut(&workspace_id)
            && index < region.tabs.len()
        {
            region.active_tab = index;
        }
    }

    /// The tab `workspace_id`'s region shows.
    pub fn active_tab_mut(&mut self, workspace_id: WorkspaceId) -> Option<&mut TabDraft> {
        let region = self.regions.get_mut(&workspace_id)?;
        region.tabs.get_mut(region.active_tab)
    }

    /// One region's tabs, if it has any.
    #[must_use]
    pub fn region(&self, workspace_id: WorkspaceId) -> Option<&RegionDraft> {
        self.regions.get(&workspace_id)
    }

    /// Take one region's tabs out, leaving it with none.
    pub fn take_region(&mut self, workspace_id: WorkspaceId) -> RegionDraft {
        self.regions.remove(&workspace_id).unwrap_or_default()
    }
}

/// A window rebuilt from a cold-restart snapshot.
pub struct RebuiltWindow {
    pub layout: WindowLayout,
    pub tabs: TabDrafts,
    pub panes: HashMap<PaneId, PaneRestore>,
    pub launches: VecDeque<ReplayLaunch>,
}

struct ReplayRebuildContext<'a> {
    layout: &'a WindowLayout,
    tabs: &'a mut TabDrafts,
    panes: &'a mut HashMap<PaneId, PaneRestore>,
    launches: &'a mut VecDeque<ReplayLaunch>,
    records: &'a [LaunchRecord],
}

/// Build a fresh shell launch binding with a new launch id.
#[must_use]
pub fn new_shell_binding(cwd: Option<PathBuf>) -> LaunchBinding {
    LaunchBinding {
        launch_id: new_launch_id(),
        kind: LaunchKind::Shell,
        fallback_cwd: cwd,
        resume: None,
    }
}

/// Build a fresh custom-command launch binding with a new launch id.
#[must_use]
pub fn new_custom_binding(argv: Vec<String>, cwd: Option<PathBuf>) -> LaunchBinding {
    LaunchBinding {
        launch_id: new_launch_id(),
        kind: LaunchKind::CustomCommand { argv },
        fallback_cwd: cwd,
        resume: None,
    }
}

/// Build a fresh launch-only tool binding with a new launch id.
#[must_use]
pub fn new_shell_tool_binding(tool: ShellTool, cwd: Option<PathBuf>) -> LaunchBinding {
    LaunchBinding {
        launch_id: new_launch_id(),
        kind: LaunchKind::ShellTool { tool },
        fallback_cwd: cwd,
        resume: None,
    }
}

/// Build a fresh AI launch binding with a new launch id.
#[must_use]
pub fn new_ai_binding(
    provider: AiProvider,
    resume_mode: AiResumeMode,
    cwd: Option<PathBuf>,
    conversation_id: Option<String>,
) -> LaunchBinding {
    LaunchBinding {
        launch_id: new_launch_id(),
        kind: LaunchKind::Ai { provider, resume_mode, conversation_id },
        fallback_cwd: cwd,
        resume: None,
    }
}

/// Serialise the live window layout and pane metadata into a persistable
/// snapshot for cold-restart recovery.
#[must_use]
pub fn snapshot_window_restore<S: BuildHasher>(
    window_id: WindowId,
    layout: &WindowLayout,
    tabs: &TabDrafts,
    panes: &HashMap<PaneId, PaneRestore, S>,
) -> WindowRestoreState {
    WindowRestoreState {
        version: RESTORE_SCHEMA_VERSION,
        window_id,
        focused_workspace_id: layout.focused_workspace_id(),
        root: snapshot_workspace_tree(&layout.to_tree()),
        workspaces: snapshot_workspaces(layout, tabs, panes),
        launches: snapshot_launches(layout, tabs, panes),
    }
}

/// Rebuild a [`RebuiltWindow`] from a persisted snapshot.
#[must_use]
pub fn prepare_replay(snapshot: &WindowRestoreState) -> RebuiltWindow {
    rebuild_layout_from_snapshot(snapshot)
}

/// Promote a legacy persisted [`ShellTool::Pi`] launch to a fresh tracked
/// [`AiProvider::Pi`] launch when the connected server has negotiated
/// structured Pi support, so a cold replay relaunches Pi through the same
/// server-owned AI path a live `new_pi_tab` chord uses instead of the legacy
/// tool exec. A legacy record never carries a session file, so a promoted
/// launch always requests [`AiResumeMode::New`]; a record written as
/// [`LaunchKind::Ai`] is what resumes one. Without negotiated support (or for
/// every other launch kind) the window is returned unchanged.
#[must_use]
pub fn promote_pi_replay_launches(mut rebuilt: RebuiltWindow, pi_provider: bool) -> RebuiltWindow {
    if !pi_provider {
        return rebuilt;
    }
    for pane in rebuilt.panes.values_mut() {
        if matches!(pane.launch_binding.kind, LaunchKind::ShellTool { tool: ShellTool::Pi }) {
            pane.launch_binding.kind = pi_ai_launch_kind();
        }
    }
    for launch in &mut rebuilt.launches {
        if matches!(launch.command, ReplayCommand::Tool(ShellTool::Pi)) {
            launch.command = ReplayCommand::AiFresh { provider: AiProvider::Pi };
            launch.session_launch = replay_launch_values(&launch.command);
        }
    }
    rebuilt
}

fn pi_ai_launch_kind() -> LaunchKind {
    LaunchKind::Ai {
        provider: AiProvider::Pi,
        resume_mode: AiResumeMode::New,
        conversation_id: None,
    }
}

/// Build structured AI intent for a fresh launch or cold-restart replay.
#[must_use]
pub fn ai_launch_values(
    provider: AiProvider,
    resume_mode: AiResumeMode,
    conversation_id: Option<String>,
) -> SessionLaunchValues {
    SessionLaunchValues {
        ai_launch: Some(AiLaunchSpec { provider, resume_mode, conversation_id }),
        ..SessionLaunchValues::default()
    }
}

/// Build launch intent for a launch-only tool tab.
#[must_use]
pub fn shell_tool_launch_values(tool: ShellTool) -> SessionLaunchValues {
    SessionLaunchValues { shell_tool: Some(tool), ..SessionLaunchValues::default() }
}

/// Build wire values for a cold-restart replay command.
#[must_use]
pub fn replay_launch_values(command: &ReplayCommand) -> SessionLaunchValues {
    match command {
        ReplayCommand::Shell => SessionLaunchValues::default(),
        ReplayCommand::Custom(argv) => {
            SessionLaunchValues { command: Some(argv.clone()), ..SessionLaunchValues::default() }
        }
        ReplayCommand::AiTargeted { provider, conversation_id } => {
            ai_launch_values(*provider, AiResumeMode::Resume, Some(conversation_id.clone()))
        }
        ReplayCommand::AiGeneric { provider } => {
            ai_launch_values(*provider, AiResumeMode::Resume, None)
        }
        ReplayCommand::AiFresh { provider } => ai_launch_values(*provider, AiResumeMode::New, None),
        ReplayCommand::Tool(tool) => shell_tool_launch_values(*tool),
        ReplayCommand::Program(program) => SessionLaunchValues {
            resume_program: Some(program.clone()),
            ..SessionLaunchValues::default()
        },
    }
}

/// Derive a [`ReplayCommand`] from a persisted launch record.
///
/// A program that said how it comes back is brought back that way and no
/// other: its own command carries the flags it was started with, which a
/// launch rebuilt from `kind` would drop.
#[must_use]
pub fn replay_command_from_record(record: &LaunchRecord) -> ReplayCommand {
    if let Some(program) = &record.resume {
        return ReplayCommand::Program(program.clone());
    }
    match &record.kind {
        LaunchKind::Shell => ReplayCommand::Shell,
        LaunchKind::CustomCommand { argv } => ReplayCommand::Custom(argv.clone()),
        LaunchKind::Ai { provider, conversation_id: Some(id), .. } => {
            ReplayCommand::AiTargeted { provider: *provider, conversation_id: id.clone() }
        }
        LaunchKind::Ai { provider, conversation_id: None, .. } => {
            ReplayCommand::AiGeneric { provider: *provider }
        }
        LaunchKind::ShellTool { tool } => ReplayCommand::Tool(*tool),
    }
}

// ---------------------------------------------------------------------------
// Grid sizing
// ---------------------------------------------------------------------------

/// The terminal grid that fits inside `rect` at `cell_size`, in whole cells.
///
/// The one grid formula in the client: the live republish
/// (`TerminalView::grid_size_for`) and the cold-restart replay both resolve a
/// pane through here, so the size a PTY is created at and the size it is
/// resized to can never come from different arithmetic.
///
/// `rect` is the rect the pane actually *paints* into — every chrome band
/// (region tab bar, pane border, prompt strip) is subtracted by the caller that
/// owns it, because only that caller knows whether the band is there. What this
/// function guarantees is the rendering invariant the PTY depends on:
/// `cols * cell_width <= rect.width`, so a line of exactly `cols` characters
/// occupies exactly one painted row. Dividing and flooring does not guarantee
/// that — at `cell_width = 6.3` and `rect.width = 428.4` the `f32` quotient
/// floors to 68 while only 67 columns fit, and the application then pads every
/// status line one column past the right edge.
#[must_use]
pub fn grid_for_rect(rect: Rect, cell_size: (f32, f32)) -> GridSize {
    grid_from_pixels(rect.width, rect.height, cell_size.0, cell_size.1)
}

fn grid_axis_units(extent: f32, cell_size: f32) -> u16 {
    if cell_size <= 0.0 || !extent.is_finite() || extent <= 0.0 {
        return 1;
    }

    let mut low = 0u16;
    let mut high = u16::MAX;
    while low < high {
        let mid = low + (high - low).saturating_add(1) / 2;
        if f32::from(mid) * cell_size <= extent {
            low = mid;
        } else {
            high = mid.saturating_sub(1);
        }
    }

    low.max(1)
}

fn grid_from_pixels(width: f32, height: f32, cell_w: f32, cell_h: f32) -> GridSize {
    GridSize { cols: grid_axis_units(width, cell_w), rows: grid_axis_units(height, cell_h) }
}

/// Convert a pane grid to a [`TerminalSize`] carrying cell dimensions.
#[must_use]
pub fn terminal_size_for_grid(grid: GridSize, cell_size: (f32, f32)) -> TerminalSize {
    TerminalSize {
        cols: grid.cols,
        rows: grid.rows,
        cell_width: round_positive_f32_to_u16(cell_size.0),
        cell_height: round_positive_f32_to_u16(cell_size.1),
    }
}

/// The Codex 0x0 exception: pick the attach dimensions for a reattaching
/// session, sending a zero-sized [`TerminalSize`] for Codex so the server does
/// not pre-size its Ink-rendered PTY (Codex reflows from its own SIGWINCH).
///
/// The server half is what makes the zero meaningful:
/// `attach_flow::send_attach_replay` skips its pre-snapshot resize unless
/// `has_grid()`. The one caller is the client's reconnect path, which pairs the
/// zero with a deferred republish so the real grid still arrives — after the
/// replay, as an ordinary resize.
#[must_use]
pub fn attach_dimensions_for_session(
    grid: Option<GridSize>,
    cell_size: (f32, f32),
    is_codex: bool,
) -> TerminalSize {
    if is_codex {
        return TerminalSize::default();
    }
    grid.map_or_else(TerminalSize::default, |grid| terminal_size_for_grid(grid, cell_size))
}

/// Round a positive pixel measurement to a `u16` protocol field.
///
/// Returns 0 for anything non-finite or non-positive. Shared with the client
/// binary so cell metrics reported after a live font reload use the same
/// conversion as the ones reported during restore replay.
#[must_use]
pub fn round_positive_f32_to_u16(value: f32) -> u16 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    // `value.round()` is integer-valued, so the largest `u16` not exceeding it
    // reproduces the rounded integer (clamped to `u16::MAX`) without a
    // lint-tripping float-to-int cast.
    grid_axis_units(value.round(), 1.0)
}

// ---------------------------------------------------------------------------
// --restore-child fan-out (ported from the legacy main.rs helpers)
// ---------------------------------------------------------------------------

/// The CLI flag a fanned-out restore child carries.
pub const RESTORE_CHILD_ARG: &str = "--restore-child";

/// Return `true` when `args` contains the `--restore-child` flag.
///
/// A restore child claims exactly one additional index entry and must never fan
/// out again, so callers gate the spawn loop on this being `false`.
#[must_use]
pub fn is_restore_child<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter().any(|arg| arg.as_ref() == RESTORE_CHILD_ARG)
}

/// Spawn `count` fresh `--restore-child` client processes, each of which claims
/// one remaining restore index entry. A detached reaper thread waits on every
/// child so no zombies accumulate. Callers must pass `count = 0` (a no-op) when
/// the current process is itself a restore child.
pub fn spawn_restore_children(count: usize) {
    for _ in 0..count {
        spawn_restore_child();
    }
}

fn spawn_restore_child() {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            tracing::warn!(error = %error, "cannot resolve current exe to spawn restore child");
            return;
        }
    };
    match std::process::Command::new(&exe).arg(RESTORE_CHILD_ARG).spawn() {
        Ok(mut child) => {
            let pid = child.id();
            tracing::info!(pid, "spawned restore window process");
            std::thread::spawn(move || {
                drop(child.wait());
            });
        }
        Err(error) => {
            tracing::warn!(exe = %exe.display(), error = %error, "failed to spawn restore window");
        }
    }
}

// ---------------------------------------------------------------------------
// Snapshot / rebuild internals (ported from the legacy restore_replay.rs)
// ---------------------------------------------------------------------------

fn collect_launch_ids_from_pane_snapshot(node: &PaneSnapshot, out: &mut Vec<String>) {
    match node {
        PaneSnapshot::Leaf { launch_id } => out.push(launch_id.clone()),
        PaneSnapshot::Split { first, second, .. } => {
            collect_launch_ids_from_pane_snapshot(first, out);
            collect_launch_ids_from_pane_snapshot(second, out);
        }
    }
}

fn rebuild_layout_from_snapshot(snapshot: &WindowRestoreState) -> RebuiltWindow {
    let mut layout = layout_from_snapshot(&snapshot.root, snapshot.focused_workspace_id);
    for workspace in &snapshot.workspaces {
        if let Some(slot) = layout.find_workspace_mut(workspace.workspace_id) {
            slot.name.clone_from(&workspace.name);
            slot.accent_color = workspace.accent_color;
        }
    }
    let mut tabs = TabDrafts::default();
    let mut panes = HashMap::new();
    let mut launches = VecDeque::new();
    let mut context = ReplayRebuildContext {
        layout: &layout,
        tabs: &mut tabs,
        panes: &mut panes,
        launches: &mut launches,
        records: &snapshot.launches,
    };

    for workspace in &snapshot.workspaces {
        apply_workspace_snapshot(workspace, &mut context);
    }

    RebuiltWindow { layout, tabs, panes, launches }
}

fn layout_from_snapshot(
    root: &WorkspaceLayoutSnapshot,
    focused_workspace_id: WorkspaceId,
) -> WindowLayout {
    let tree = workspace_tree_from_snapshot(root);
    let mut layout = WindowLayout::from_tree(&tree);
    layout.set_focused_workspace(focused_workspace_id);
    layout
}

fn apply_workspace_snapshot(workspace: &WorkspaceSnapshot, context: &mut ReplayRebuildContext<'_>) {
    // A workspace the saved topology has no region for restores nothing.
    if context.layout.find_workspace(workspace.workspace_id).is_none() {
        return;
    }

    for tab in &workspace.tabs {
        restore_tab_snapshot(workspace, tab, context);
    }

    context.tabs.set_active_tab(workspace.workspace_id, workspace.active_tab_index);
}

fn restore_tab_snapshot(
    workspace: &WorkspaceSnapshot,
    tab: &TabSnapshot,
    context: &mut ReplayRebuildContext<'_>,
) {
    let placeholder_session = SessionId::new();
    let pane_pairs = context
        .tabs
        .add_tab(workspace.workspace_id, placeholder_session, &restore_pane_tree(&tab.pane_tree))
        .unwrap_or_default();
    let tab_placeholder_session_id =
        pane_pairs.first().map(|(placeholder_session_id, _)| *placeholder_session_id);

    let mut focused_pane_id = None;
    let mut launch_ids = Vec::new();
    collect_launch_ids_from_pane_snapshot(&tab.pane_tree, &mut launch_ids);

    for (launch_id, (placeholder_session_id, pane_id)) in launch_ids.into_iter().zip(pane_pairs) {
        if let Some(record) = context.records.iter().find(|record| record.launch_id == launch_id) {
            if launch_id == tab.focused_launch_id {
                focused_pane_id = Some(pane_id);
            }
            queue_from_launch_record(
                ReplaySlot {
                    workspace_id: workspace.workspace_id,
                    placeholder_session_id,
                    pane_id,
                    is_tab: Some(placeholder_session_id) == tab_placeholder_session_id,
                },
                record,
                context,
            );
        }
    }

    // The tab just added is the one its region shows until the caller's
    // `set_active_tab` says otherwise.
    if let Some(focused_pane_id) = focused_pane_id
        && let Some(restored_tab) = context.tabs.active_tab_mut(workspace.workspace_id)
    {
        if let Some(tab_placeholder_session_id) = tab_placeholder_session_id {
            restored_tab.session_id = tab_placeholder_session_id;
        }
        restored_tab.focused_pane = focused_pane_id;
    }
}

fn restore_pane_tree(snapshot: &PaneSnapshot) -> PaneTreeNode {
    match snapshot {
        PaneSnapshot::Leaf { .. } => PaneTreeNode::Leaf { session_id: SessionId::new() },
        PaneSnapshot::Split { direction, ratio, first, second } => PaneTreeNode::Split {
            direction: *direction,
            ratio: *ratio,
            first: Box::new(restore_pane_tree(first)),
            second: Box::new(restore_pane_tree(second)),
        },
    }
}

/// Where one replayed launch lands: the region and pane it rebuilds, the
/// placeholder session id its `CreateSession` answer replaces, and whether it
/// is the root that recreates its tab rather than a pane inside one.
#[derive(Clone, Copy)]
struct ReplaySlot {
    workspace_id: WorkspaceId,
    placeholder_session_id: SessionId,
    pane_id: PaneId,
    is_tab: bool,
}

fn queue_from_launch_record(
    slot: ReplaySlot,
    record: &LaunchRecord,
    context: &mut ReplayRebuildContext<'_>,
) {
    let ReplaySlot { workspace_id, placeholder_session_id, pane_id, is_tab } = slot;
    let binding = LaunchBinding {
        launch_id: record.launch_id.clone(),
        // A pane brought back by its program's own command is a plain shell
        // until that program announces itself again. Keeping the old kind
        // would relaunch it without its flags if the server refuses the
        // command now and the record is dropped.
        kind: if record.resume.is_some() { LaunchKind::Shell } else { record.kind.clone() },
        fallback_cwd: record.cwd.clone(),
        resume: record.resume.clone(),
    };
    let last_conversation_id = match &record.kind {
        LaunchKind::Ai { conversation_id: Some(conv_id), .. } => Some(conv_id.clone()),
        _ => None,
    };
    let pane = PaneRestore {
        session_id: placeholder_session_id,
        workspace_id,
        launch_binding: binding.clone(),
        cwd: binding.fallback_cwd.clone(),
        // A restored pane starts with its bar shown: the dismissal is a
        // live-session gesture and is not carried in the launch record.
        prompts: PromptBarData::from(record.prompts.clone()),
        last_conversation_id,
    };
    context.panes.insert(pane_id, pane);
    let command = replay_command_from_record(record);
    let session_launch = replay_launch_values(&command);
    context.launches.push_back(ReplayLaunch {
        placeholder_session_id,
        is_tab,
        workspace_id,
        pane_id,
        cwd: binding.fallback_cwd.clone(),
        command,
        session_launch,
        launch_id: record.launch_id.clone(),
    });
}

fn snapshot_workspace_tree(node: &WorkspaceTreeNode) -> WorkspaceLayoutSnapshot {
    match node {
        WorkspaceTreeNode::Leaf { workspace_id, .. } => {
            WorkspaceLayoutSnapshot::Leaf { workspace_id: *workspace_id }
        }
        WorkspaceTreeNode::Split { direction, ratio, first, second } => {
            WorkspaceLayoutSnapshot::Split {
                direction: *direction,
                ratio: *ratio,
                first: Box::new(snapshot_workspace_tree(first)),
                second: Box::new(snapshot_workspace_tree(second)),
            }
        }
    }
}

fn workspace_tree_from_snapshot(node: &WorkspaceLayoutSnapshot) -> WorkspaceTreeNode {
    match node {
        WorkspaceLayoutSnapshot::Leaf { workspace_id } => WorkspaceTreeNode::Leaf {
            workspace_id: *workspace_id,
            session_ids: Vec::new(),
            pane_trees: Vec::new(),
            // This builds only the region topology. The tabs, and which one
            // each region shows, are restored beside it in `TabDrafts`.
            active_tab_index: 0,
        },
        WorkspaceLayoutSnapshot::Split { direction, ratio, first, second } => {
            WorkspaceTreeNode::Split {
                direction: *direction,
                ratio: *ratio,
                first: Box::new(workspace_tree_from_snapshot(first)),
                second: Box::new(workspace_tree_from_snapshot(second)),
            }
        }
    }
}

fn snapshot_workspaces<S: BuildHasher>(
    layout: &WindowLayout,
    tabs: &TabDrafts,
    panes: &HashMap<PaneId, PaneRestore, S>,
) -> Vec<WorkspaceSnapshot> {
    layout
        .workspace_ids_in_order()
        .into_iter()
        .filter_map(|workspace_id| layout.find_workspace(workspace_id))
        .map(|workspace| {
            let region = tabs.region(workspace.workspace_id);
            WorkspaceSnapshot {
                workspace_id: workspace.workspace_id,
                name: workspace.name.clone(),
                accent_color: workspace.accent_color,
                active_tab_index: region.map_or(0, |region| region.active_tab),
                tabs: region.map_or_else(Vec::new, |region| {
                    region.tabs.iter().map(|tab| snapshot_tab(tab, panes)).collect()
                }),
            }
        })
        .collect()
}

fn snapshot_tab<S: BuildHasher>(
    tab: &TabDraft,
    panes: &HashMap<PaneId, PaneRestore, S>,
) -> TabSnapshot {
    TabSnapshot {
        focused_launch_id: panes
            .get(&tab.focused_pane)
            .map(|pane| pane.launch_binding.launch_id.clone())
            .unwrap_or_default(),
        pane_tree: snapshot_pane_tree(tab.pane_layout.root(), panes),
    }
}

fn snapshot_pane_tree<S: BuildHasher>(
    node: &LayoutNode,
    panes: &HashMap<PaneId, PaneRestore, S>,
) -> PaneSnapshot {
    match node {
        LayoutNode::Leaf(pane_id) => PaneSnapshot::Leaf {
            launch_id: panes
                .get(pane_id)
                .map(|pane| pane.launch_binding.launch_id.clone())
                .unwrap_or_default(),
        },
        LayoutNode::Split { direction, ratio, first, second } => PaneSnapshot::Split {
            direction: snapshot_direction(*direction),
            ratio: *ratio,
            first: Box::new(snapshot_pane_tree(first, panes)),
            second: Box::new(snapshot_pane_tree(second, panes)),
        },
    }
}

fn snapshot_launches<S: BuildHasher>(
    layout: &WindowLayout,
    tabs: &TabDrafts,
    panes: &HashMap<PaneId, PaneRestore, S>,
) -> Vec<LaunchRecord> {
    let mut launches = Vec::new();
    for workspace_id in layout.workspace_ids_in_order() {
        let Some(region) = tabs.region(workspace_id) else { continue };
        for tab in &region.tabs {
            launches.extend(tab.pane_layout.all_pane_ids().into_iter().filter_map(|pane_id| {
                let pane = panes.get(&pane_id)?;
                Some(LaunchRecord {
                    launch_id: pane.launch_binding.launch_id.clone(),
                    cwd: pane.cwd.clone().or_else(|| pane.launch_binding.fallback_cwd.clone()),
                    kind: pane.launch_binding.kind.clone(),
                    prompts: pane.prompts.prompts.clone(),
                    resume: pane.launch_binding.resume.clone(),
                })
            }));
        }
    }
    launches
}

fn snapshot_direction(direction: SplitDirection) -> LayoutDirection {
    match direction {
        SplitDirection::Horizontal => LayoutDirection::Horizontal,
        SplitDirection::Vertical => LayoutDirection::Vertical,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scribe_common::protocol::SessionPromptState;

    use crate::restore_state::{LaunchKind, PaneSnapshot, TabSnapshot, WorkspaceSnapshot};

    fn shell_record(launch_id: &str, cwd: &str) -> LaunchRecord {
        LaunchRecord {
            launch_id: launch_id.to_owned(),
            cwd: Some(PathBuf::from(cwd)),
            kind: LaunchKind::Shell,
            prompts: SessionPromptState::default(),
            resume: None,
        }
    }

    fn single_pane_snapshot(
        window_id: WindowId,
        workspace_id: WorkspaceId,
        launch_id: &str,
    ) -> WindowRestoreState {
        WindowRestoreState {
            version: 1,
            window_id,
            focused_workspace_id: workspace_id,
            root: WorkspaceLayoutSnapshot::Leaf { workspace_id },
            workspaces: vec![WorkspaceSnapshot {
                workspace_id,
                name: Some("proj".to_owned()),
                accent_color: [0.4, 0.5, 0.6, 1.0],
                active_tab_index: 0,
                tabs: vec![TabSnapshot {
                    focused_launch_id: launch_id.to_owned(),
                    pane_tree: PaneSnapshot::Leaf { launch_id: launch_id.to_owned() },
                }],
            }],
            launches: vec![shell_record(launch_id, "/tmp/proj")],
        }
    }

    /// Adding a draft tab shows it, so a replay sets the shown tab only once
    /// every tab of the region is in; an index past the tabs changes nothing.
    #[test]
    fn a_draft_region_shows_the_last_tab_added_until_told_otherwise() {
        let workspace_id = WorkspaceId::new();
        let mut drafts = TabDrafts::default();
        let sessions = [SessionId::new(), SessionId::new(), SessionId::new()];
        for session_id in sessions {
            drafts.add_tab(workspace_id, session_id, &PaneTreeNode::Leaf { session_id });
        }
        assert_eq!(drafts.region(workspace_id).map(|region| region.active_tab), Some(2));

        drafts.set_active_tab(workspace_id, 1);
        assert_eq!(
            drafts.active_tab_mut(workspace_id).map(|tab| tab.session_id),
            Some(sessions[1])
        );
        drafts.set_active_tab(workspace_id, 3);
        assert_eq!(drafts.region(workspace_id).map(|region| region.active_tab), Some(1));
    }

    /// A split pane tree becomes one draft tab whose panes are paired with
    /// their sessions in depth-first order, the root pane first and focused.
    #[test]
    fn a_draft_tab_pairs_the_panes_of_a_split_in_order() {
        let (root, split) = (SessionId::new(), SessionId::new());
        let tree = PaneTreeNode::Split {
            direction: LayoutDirection::Horizontal,
            ratio: 0.6,
            first: Box::new(PaneTreeNode::Leaf { session_id: root }),
            second: Box::new(PaneTreeNode::Leaf { session_id: split }),
        };
        let workspace_id = WorkspaceId::new();
        let mut drafts = TabDrafts::default();
        let pairs = drafts.add_tab(workspace_id, root, &tree).expect("the tree has leaves");
        let (sessions, panes): (Vec<SessionId>, Vec<PaneId>) = pairs.into_iter().unzip();
        assert_eq!(sessions, [root, split]);

        let tab = drafts.active_tab_mut(workspace_id).expect("the tab was added");
        assert_eq!(tab.pane_layout.all_pane_ids(), panes);
        assert_eq!(Some(tab.focused_pane), panes.first().copied());
    }

    // @lat: [[client#GPUI Client Spike#Cold Restart Restore#Replay rebuilds layout and queue]]
    #[test]
    fn prepare_replay_rebuilds_layout_and_queue() {
        let window_id = WindowId::new();
        let workspace_id = WorkspaceId::new();
        let snapshot = single_pane_snapshot(window_id, workspace_id, "launch-a");

        let rebuilt = prepare_replay(&snapshot);

        assert_eq!(rebuilt.launches.len(), 1);
        let launch = &rebuilt.launches[0];
        assert_eq!(launch.workspace_id, workspace_id);
        assert_eq!(launch.launch_id, "launch-a");
        assert_eq!(launch.cwd.as_deref(), Some(std::path::Path::new("/tmp/proj")));
        assert!(matches!(launch.command, ReplayCommand::Shell));
        // The pane metadata is keyed by the same pane id as the launch.
        let pane = rebuilt.panes.get(&launch.pane_id).expect("pane restored");
        assert_eq!(pane.workspace_id, workspace_id);
        // The focused workspace and its accent survive the round trip.
        assert_eq!(rebuilt.layout.focused_workspace_id(), workspace_id);
        assert_eq!(
            rebuilt.layout.find_workspace(workspace_id).map(|w| w.accent_color),
            Some([0.4, 0.5, 0.6, 1.0])
        );
    }

    // @lat: [[client#GPUI Client Spike#Cold Restart Restore#Snapshot survives rebuild round trip]]
    #[test]
    fn snapshot_after_rebuild_matches_original_structure() {
        let window_id = WindowId::new();
        let workspace_id = WorkspaceId::new();
        let snapshot = single_pane_snapshot(window_id, workspace_id, "launch-a");

        let rebuilt = prepare_replay(&snapshot);
        let reserialised =
            snapshot_window_restore(window_id, &rebuilt.layout, &rebuilt.tabs, &rebuilt.panes);

        assert_eq!(reserialised.window_id, window_id);
        assert_eq!(reserialised.focused_workspace_id, workspace_id);
        assert_eq!(reserialised.workspaces.len(), 1);
        assert_eq!(reserialised.workspaces[0].tabs.len(), 1);
        assert_eq!(reserialised.workspaces[0].tabs[0].focused_launch_id, "launch-a");
        assert_eq!(reserialised.launches.len(), 1);
        assert_eq!(reserialised.launches[0].launch_id, "launch-a");
        assert!(reserialised.is_replayable());
    }

    #[test]
    fn replay_marks_one_root_per_tab_and_panes_as_non_tabs() {
        let window_id = WindowId::new();
        let workspace_id = WorkspaceId::new();
        let snapshot = WindowRestoreState {
            version: 1,
            window_id,
            focused_workspace_id: workspace_id,
            root: WorkspaceLayoutSnapshot::Leaf { workspace_id },
            workspaces: vec![WorkspaceSnapshot {
                workspace_id,
                name: None,
                accent_color: [0.0; 4],
                active_tab_index: 1,
                tabs: vec![
                    TabSnapshot {
                        focused_launch_id: "launch-b".to_owned(),
                        pane_tree: PaneSnapshot::Split {
                            direction: LayoutDirection::Horizontal,
                            ratio: 0.5,
                            first: Box::new(PaneSnapshot::Leaf {
                                launch_id: "launch-a".to_owned(),
                            }),
                            second: Box::new(PaneSnapshot::Leaf {
                                launch_id: "launch-b".to_owned(),
                            }),
                        },
                    },
                    TabSnapshot {
                        focused_launch_id: "launch-c".to_owned(),
                        pane_tree: PaneSnapshot::Leaf { launch_id: "launch-c".to_owned() },
                    },
                ],
            }],
            launches: vec![
                shell_record("launch-a", "/tmp/a"),
                shell_record("launch-b", "/tmp/b"),
                shell_record("launch-c", "/tmp/c"),
            ],
        };

        let rebuilt = prepare_replay(&snapshot);
        assert_eq!(rebuilt.launches.len(), 3);
        assert_eq!(
            rebuilt.launches.iter().map(|launch| launch.is_tab).collect::<Vec<_>>(),
            [true, false, true],
            "only each tab root creates a strip entry during replay"
        );
    }

    // @lat: [[client#GPUI Client Spike#Cold Restart Restore#Prompt state survives the snapshot round trip]]
    #[test]
    fn prompt_state_survives_snapshot_round_trip() {
        let window_id = WindowId::new();
        let workspace_id = WorkspaceId::new();
        let mut snapshot = single_pane_snapshot(window_id, workspace_id, "launch-a");
        let saved = &mut snapshot.launches[0];
        saved.prompts.first_prompt = Some("build the thing".to_owned());
        saved.prompts.latest_prompt = Some("now ship it".to_owned());
        saved.prompts.latest_prompt_at = Some(1_700_000_000);
        saved.prompts.latest_prompt_finished_at = Some(1_700_000_042);
        saved.prompts.prompt_count = 7;

        let rebuilt = prepare_replay(&snapshot);
        let pane = rebuilt.panes.values().next().expect("pane restored");
        assert_eq!(pane.prompts.prompts.prompt_count, 7);
        assert_eq!(pane.prompts.prompts.latest_prompt_at, Some(1_700_000_000));
        assert_eq!(pane.prompts.prompts.latest_prompt_finished_at, Some(1_700_000_042));

        let reserialised =
            snapshot_window_restore(window_id, &rebuilt.layout, &rebuilt.tabs, &rebuilt.panes);
        let written = &reserialised.launches[0];
        assert_eq!(written.prompts.first_prompt.as_deref(), Some("build the thing"));
        assert_eq!(written.prompts.latest_prompt.as_deref(), Some("now ship it"));
        assert_eq!(written.prompts.latest_prompt_at, Some(1_700_000_000));
        assert_eq!(written.prompts.latest_prompt_finished_at, Some(1_700_000_042));
        assert_eq!(written.prompts.prompt_count, 7);
    }

    // @lat: [[client#GPUI Client Spike#Cold Restart Restore#Grid sized before launch]]
    #[test]
    fn grids_sized_from_restored_geometry() {
        let rect = Rect { x: 0.0, y: 0.0, width: 800.0, height: 480.0 };
        assert_eq!(grid_for_rect(rect, (8.0, 16.0)), GridSize { cols: 100, rows: 30 });
    }

    // @lat: [[client#GPUI Client Spike#Pane Grid Sizing#Published grid fits the painted pane]]
    #[test]
    fn published_grid_never_overruns_the_painted_rect() {
        // Fractional cell metrics are the norm: a font's advance width is
        // whatever the rasteriser reports, not a whole pixel.
        let cells = [(6.3_f32, 13.0_f32), (8.0, 16.0), (9.916_667, 21.5), (7.203_1, 17.4)];
        for (cell_w, cell_h) in cells {
            let mut width = 400.0_f32;
            while width < 460.0 {
                width += 0.1;
                let rect = Rect { x: 0.0, y: 0.0, width, height: width };
                let grid = grid_for_rect(rect, (cell_w, cell_h));
                // A line of exactly `cols` characters has to fit on one
                // painted row: the application right-pads to the width the
                // PTY reports, so one column of overrun wraps every status
                // line onto the next row.
                assert!(
                    f32::from(grid.cols) * cell_w <= width,
                    "cols {} overruns width {width} at cell width {cell_w}",
                    grid.cols
                );
                assert!(f32::from(grid.rows) * cell_h <= width);
                // ...and the grid is the largest one that does fit, so the
                // rightmost painted column is never left dead.
                assert!(f32::from(grid.cols + 1) * cell_w > width || grid.cols == u16::MAX);
            }
        }
    }

    // @lat: [[client#GPUI Client Spike#Pane Grid Sizing#Divide and floor overruns the pane]]
    #[test]
    fn exact_fit_beats_divide_and_floor() {
        // `(428.4 / 6.3).floor()` is 68 in `f32`, but 68 cells span 428.4004
        // pixels — one column more than the pane can paint. This pair is the
        // regression that made every right-padded status line wrap.
        let rect = Rect { x: 0.0, y: 0.0, width: 428.4, height: 100.0 };
        assert_eq!(grid_for_rect(rect, (6.3, 10.0)).cols, 67);
        assert!(((428.4_f32 / 6.3_f32).floor() - 68.0).abs() < f32::EPSILON);
    }

    // @lat: [[client#GPUI Client Spike#Cold Restart Restore#Codex reattach sends zero size]]
    #[test]
    fn codex_reattach_keeps_zero_size_exception() {
        let grid = GridSize { cols: 100, rows: 30 };
        let non_codex = attach_dimensions_for_session(Some(grid), (8.0, 16.0), false);
        assert_eq!(non_codex.cols, 100);
        assert_eq!(non_codex.rows, 30);
        assert_eq!(non_codex.cell_width, 8);

        // Codex sessions attach at 0x0 so the server does not pre-size the PTY.
        let codex = attach_dimensions_for_session(Some(grid), (8.0, 16.0), true);
        assert_eq!(codex, TerminalSize::default());
        assert!(!codex.has_grid());
    }

    // @lat: [[client#GPUI Client Spike#Cold Restart Restore#Restore child never fans out]]
    #[test]
    fn restore_child_flag_detection() {
        assert!(is_restore_child(["scribe", "--restore-child"]));
        assert!(!is_restore_child(["scribe", "--window-id", "abc"]));
        // A restore child passes count 0 so it never fans out again; this is a
        // no-op that must not panic.
        spawn_restore_children(0);
    }

    // @lat: [[client#GPUI Client Spike#Cold Restart Restore#Tool replay relaunches the tool]]
    #[test]
    fn tool_replay_uses_structured_launch_only() {
        let record = LaunchRecord {
            launch_id: "tool-1".to_owned(),
            cwd: Some(PathBuf::from("/tmp/proj")),
            kind: LaunchKind::ShellTool { tool: ShellTool::Pi },
            prompts: SessionPromptState::default(),
            resume: None,
        };
        let command = replay_command_from_record(&record);
        assert!(matches!(command, ReplayCommand::Tool(ShellTool::Pi)));

        // A cold restart relaunches the tool through the same server-owned
        // shell path a live chord uses: no argv, and no AI intent that would
        // hand the pane a provider it never had.
        let launch = replay_launch_values(&command);
        assert!(launch.command.is_none());
        assert!(launch.ai_launch.is_none());
        assert_eq!(launch.shell_tool, Some(ShellTool::Pi));
    }

    // @lat: [[client#GPUI Client Spike#Cold Restart Restore#Structured AI replay]]
    #[test]
    fn ai_replay_uses_structured_launch_only() {
        let record = LaunchRecord {
            launch_id: "ai-1".to_owned(),
            cwd: None,
            kind: LaunchKind::Ai {
                provider: AiProvider::CodexCode,
                resume_mode: AiResumeMode::Resume,
                conversation_id: Some("conv-42".to_owned()),
            },
            prompts: SessionPromptState { prompt_count: 3, ..SessionPromptState::default() },
            resume: None,
        };
        let command = replay_command_from_record(&record);
        let launch = replay_launch_values(&command);
        assert!(launch.command.is_none());
        assert!(launch.shell_tool.is_none());
        assert_eq!(
            launch.ai_launch,
            Some(AiLaunchSpec {
                provider: AiProvider::CodexCode,
                resume_mode: AiResumeMode::Resume,
                conversation_id: Some("conv-42".to_owned()),
            })
        );
    }

    // @lat: [[client#GPUI Client Spike#Cold Restart Restore#Tool replay relaunches the tool]]
    #[test]
    fn pi_replay_stays_legacy_without_negotiated_support() {
        let mut snapshot = single_pane_snapshot(WindowId::new(), WorkspaceId::new(), "launch-a");
        snapshot.launches[0].kind = LaunchKind::ShellTool { tool: ShellTool::Pi };

        let rebuilt = promote_pi_replay_launches(prepare_replay(&snapshot), false);

        let pane = rebuilt.panes.values().next().expect("pane restored");
        assert!(matches!(pane.launch_binding.kind, LaunchKind::ShellTool { tool: ShellTool::Pi }));
        let launch = &rebuilt.launches[0];
        assert!(matches!(launch.command, ReplayCommand::Tool(ShellTool::Pi)));
        assert_eq!(launch.session_launch.shell_tool, Some(ShellTool::Pi));
        assert!(launch.session_launch.ai_launch.is_none());
    }

    // @lat: [[client#Client#GPUI Client Spike#Hot Restart Reattach#Retained shell-tool bindings stay structured]]
    #[test]
    fn pi_replay_promotes_to_a_fresh_tracked_launch_with_negotiated_support() {
        let mut snapshot = single_pane_snapshot(WindowId::new(), WorkspaceId::new(), "launch-a");
        snapshot.launches[0].kind = LaunchKind::ShellTool { tool: ShellTool::Pi };

        let rebuilt = promote_pi_replay_launches(prepare_replay(&snapshot), true);

        let pane = rebuilt.panes.values().next().expect("pane restored");
        assert!(matches!(
            pane.launch_binding.kind,
            LaunchKind::Ai {
                provider: AiProvider::Pi,
                resume_mode: AiResumeMode::New,
                conversation_id: None,
            }
        ));
        // A legacy record names no session file, so the promoted replay is a
        // fresh launch.
        let launch = &rebuilt.launches[0];
        assert_eq!(launch.launch_id, "launch-a");
        assert!(matches!(launch.command, ReplayCommand::AiFresh { provider: AiProvider::Pi }));
        assert_eq!(
            launch.session_launch.ai_launch,
            Some(AiLaunchSpec {
                provider: AiProvider::Pi,
                resume_mode: AiResumeMode::New,
                conversation_id: None,
            })
        );
        assert!(launch.session_launch.shell_tool.is_none());
    }

    #[test]
    fn pi_promotion_leaves_every_other_launch_kind_untouched() {
        let snapshot = single_pane_snapshot(WindowId::new(), WorkspaceId::new(), "launch-a");

        let rebuilt = promote_pi_replay_launches(prepare_replay(&snapshot), true);

        let pane = rebuilt.panes.values().next().expect("pane restored");
        assert!(matches!(pane.launch_binding.kind, LaunchKind::Shell));
        assert!(matches!(rebuilt.launches[0].command, ReplayCommand::Shell));
    }

    // @lat: [[client#GPUI Client Spike#Cold Restart Restore#A program's own resume command replays alone]]
    #[test]
    fn a_reported_resume_command_replays_in_place_of_the_launch_kind() {
        let window_id = WindowId::new();
        let mut snapshot = single_pane_snapshot(window_id, WorkspaceId::new(), "launch-a");
        let program = ResumeProgram {
            argv: ["pi", "--session", "0199", "-t", "read,grep"].map(String::from).to_vec(),
            cwd: Some(PathBuf::from("/tmp/proj")),
        };
        snapshot.launches[0].kind = LaunchKind::Ai {
            provider: AiProvider::Pi,
            resume_mode: AiResumeMode::Resume,
            conversation_id: Some("/s/session.jsonl".to_owned()),
        };
        snapshot.launches[0].resume = Some(program.clone());

        let rebuilt = promote_pi_replay_launches(prepare_replay(&snapshot), true);

        // Only the program's own command goes out: an AI launch sent beside
        // it would be `pi --session` without the read-only tool list.
        let launch = &rebuilt.launches[0].session_launch;
        assert_eq!(launch.resume_program, Some(program.clone()));
        assert!(launch.ai_launch.is_none() && launch.shell_tool.is_none());
        assert!(launch.command.is_none());
        // The pane is a plain shell until its program announces itself, so a
        // refused command cannot come back later as a flagless AI launch.
        let pane = rebuilt.panes.values().next().expect("pane restored");
        assert!(matches!(pane.launch_binding.kind, LaunchKind::Shell));
        assert_eq!(pane.launch_binding.resume, Some(program.clone()));
        // The prompt history still belongs to the conversation it was saved in.
        assert_eq!(pane.last_conversation_id.as_deref(), Some("/s/session.jsonl"));

        let reserialised =
            snapshot_window_restore(window_id, &rebuilt.layout, &rebuilt.tabs, &rebuilt.panes);
        assert_eq!(reserialised.launches[0].resume, Some(program));
    }

    // @lat: [[client#GPUI Client Spike#Cold Restart Restore#Snapshot survives rebuild round trip]]
    #[test]
    fn snapshot_keeps_a_pi_session_file_and_replays_it_as_a_resume() {
        let window_id = WindowId::new();
        let workspace_id = WorkspaceId::new();
        let snapshot = single_pane_snapshot(window_id, workspace_id, "launch-a");
        let mut rebuilt = prepare_replay(&snapshot);
        // Stand in for a live Pi pane whose extension named its session file.
        let pane = rebuilt.panes.values_mut().next().expect("pane restored");
        pane.launch_binding.kind = LaunchKind::Ai {
            provider: AiProvider::Pi,
            resume_mode: AiResumeMode::Resume,
            conversation_id: Some("/s/session.jsonl".to_owned()),
        };

        let reserialised =
            snapshot_window_restore(window_id, &rebuilt.layout, &rebuilt.tabs, &rebuilt.panes);
        let replayed = promote_pi_replay_launches(prepare_replay(&reserialised), true);

        // The file has to survive the write and the replay: it is the only
        // thing that tells the restarted Pi which session to reopen.
        assert_eq!(
            replayed.launches[0].session_launch.ai_launch,
            Some(AiLaunchSpec {
                provider: AiProvider::Pi,
                resume_mode: AiResumeMode::Resume,
                conversation_id: Some("/s/session.jsonl".to_owned()),
            })
        );
    }
}
