//! What a session picker shows: how each window is divided, and what each
//! session's screen looks like right now. Read-only, and nothing here touches
//! window ownership, attachment or input.

use std::{collections::HashMap, str::FromStr as _, time::Duration};

use scribe_common::protocol::{LayoutDirection, PaneTreeNode, WorkspaceTreeNode};
use scribe_common::terminal_images::TerminalScreenKind;
use scribe_remote_core::{
    layout::{Axis, MAX_WINDOWS, Pane, PaneNode, Window, Workspace, WorkspaceNode},
    session::{MAX_PREVIEWS, Preview, Refusal, Request, Response},
};

use super::{Arc, IpcServerState, SessionId, WindowId, WorkspaceId};

/// Name and accent of each workspace a window's tree mentions.
type WorkspaceLabels = HashMap<WorkspaceId, (Option<String>, String)>;

struct Staged {
    window: WindowId,
    tree: Option<WorkspaceTreeNode>,
    sessions: Vec<SessionId>,
}

const fn axis(direction: LayoutDirection) -> Axis {
    match direction {
        LayoutDirection::Horizontal => Axis::SideBySide,
        LayoutDirection::Vertical => Axis::Stacked,
    }
}

/// Answer the two picker requests; anything else is a caller's mistake.
pub(super) async fn dispatch(request: Request, server: &IpcServerState) -> Response {
    match request {
        Request::Layout { request_id } => {
            Response::Layout { request_id, windows: windows(server).await }
        }
        Request::Previews { request_id, session_ids } => {
            Response::Previews { request_id, previews: previews(server, &session_ids).await }
        }
        other => Response::Refused { request_id: other.id(), reason: Refusal::InvalidRequest },
    }
}

/// Every window that holds a live session, in a stable order. Sessions that
/// ended are dropped and the splits around them close up.
async fn windows(server: &IpcServerState) -> Vec<Window> {
    let (staged, labels) = {
        let workspaces = server.workspace_manager.read().await;
        let mut ids: Vec<WindowId> = workspaces.window_ids_with_sessions().into_iter().collect();
        ids.sort_by_key(|id| id.to_full_string());
        ids.truncate(MAX_WINDOWS);
        let staged: Vec<Staged> = ids
            .into_iter()
            .map(|window| Staged {
                window,
                tree: workspaces.window_tree(window).cloned(),
                sessions: workspaces.sessions_for_window(window),
            })
            .collect();
        let mut labels = WorkspaceLabels::new();
        for item in &staged {
            if let Some(tree) = &item.tree {
                collect_labels(tree, &workspaces, &mut labels);
            }
        }
        (staged, labels)
    };
    let sessions = server.live_sessions.read().await;
    let pane = |id: SessionId| {
        sessions.get(&id).map(|live| {
            let seen = live.terminal_grid_observer.observation();
            let size = match seen.active_screen {
                TerminalScreenKind::Primary => seen.primary.size,
                TerminalScreenKind::Alternate => seen.alternate.size,
            };
            Pane {
                session_id: id.to_full_string(),
                columns: size.columns,
                rows: size.rows,
                cell_width: live.meta.cell_width.max(1),
                cell_height: live.meta.cell_height.max(1),
            }
        })
    };
    staged
        .into_iter()
        .filter_map(|item| {
            let root = item.tree.as_ref().map_or_else(
                // A window that never reported its tree still lists its
                // sessions, one tab each.
                || {
                    let id = item.sessions.first().and_then(|id| sessions.get(id))?.workspace_id;
                    workspace(id, tabs_of(&item.sessions, &[], 0, &pane), &labels)
                },
                |tree| workspace_node(tree, &labels, &pane),
            )?;
            Some(Window { window_id: item.window.to_full_string(), root })
        })
        .collect()
}

fn collect_labels(
    node: &WorkspaceTreeNode,
    workspaces: &crate::workspace_manager::WorkspaceManager,
    labels: &mut WorkspaceLabels,
) {
    match node {
        WorkspaceTreeNode::Leaf { workspace_id, .. } => {
            if let Some((name, accent, ..)) = workspaces.workspace_info(*workspace_id) {
                labels.insert(*workspace_id, (name, accent));
            }
        }
        WorkspaceTreeNode::Split { first, second, .. } => {
            collect_labels(first, workspaces, labels);
            collect_labels(second, workspaces, labels);
        }
    }
}

/// The live tabs among `sessions`, and where the host's active tab landed
/// among them once ended ones are dropped.
fn tabs_of(
    sessions: &[SessionId],
    pane_trees: &[Option<PaneTreeNode>],
    active: usize,
    pane: &impl Fn(SessionId) -> Option<Pane>,
) -> (Vec<PaneNode>, usize) {
    let mut tabs = Vec::with_capacity(sessions.len());
    let mut active_tab = 0;
    for (index, session) in sessions.iter().enumerate() {
        let tab = pane_trees
            .get(index)
            .and_then(Option::as_ref)
            .map_or_else(|| pane(*session).map(PaneNode::Pane), |tree| pane_node(tree, pane));
        if let Some(tab) = tab {
            if index == active {
                active_tab = tabs.len();
            }
            tabs.push(tab);
        }
    }
    (tabs, active_tab)
}

fn workspace(
    id: WorkspaceId,
    (tabs, active_tab): (Vec<PaneNode>, usize),
    labels: &WorkspaceLabels,
) -> Option<WorkspaceNode> {
    let (name, accent) = labels.get(&id).cloned().unwrap_or_default();
    (!tabs.is_empty()).then(|| {
        WorkspaceNode::Workspace(Workspace {
            id: id.to_full_string(),
            name: name.map(|name| super::session_access::display(&name, 256)),
            accent: super::session_access::display(&accent, 16),
            tabs,
            active_tab: u16::try_from(active_tab).unwrap_or(0),
        })
    })
}

fn workspace_node(
    node: &WorkspaceTreeNode,
    labels: &WorkspaceLabels,
    pane: &impl Fn(SessionId) -> Option<Pane>,
) -> Option<WorkspaceNode> {
    match node {
        WorkspaceTreeNode::Leaf { workspace_id, session_ids, pane_trees, active_tab_index } => {
            workspace(
                *workspace_id,
                tabs_of(session_ids, pane_trees, *active_tab_index, pane),
                labels,
            )
        }
        WorkspaceTreeNode::Split { direction, ratio, first, second } => {
            match (workspace_node(first, labels, pane), workspace_node(second, labels, pane)) {
                (Some(first), Some(second)) => Some(WorkspaceNode::Split {
                    axis: axis(*direction),
                    ratio: *ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (only, None) | (None, only) => only,
            }
        }
    }
}

fn pane_node(node: &PaneTreeNode, pane: &impl Fn(SessionId) -> Option<Pane>) -> Option<PaneNode> {
    match node {
        PaneTreeNode::Leaf { session_id } => pane(*session_id).map(PaneNode::Pane),
        PaneTreeNode::Split { direction, ratio, first, second } => {
            match (pane_node(first, pane), pane_node(second, pane)) {
                (Some(first), Some(second)) => Some(PaneNode::Split {
                    axis: axis(*direction),
                    ratio: *ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (only, None) | (None, only) => only,
            }
        }
    }
}

/// The live screen of each named session that is still running. Text only:
/// a picker needs the shape of the screen, not its images. A session that
/// cannot be captured promptly is left out instead of holding up the rest.
async fn previews(server: &IpcServerState, session_ids: &[String]) -> Vec<Preview> {
    let mut previews = Vec::new();
    let mut seen = Vec::new();
    for raw in session_ids.iter().take(MAX_PREVIEWS) {
        let Ok(id) = SessionId::from_str(raw) else { continue };
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        let Some(term) =
            server.live_sessions.read().await.get(&id).map(|live| Arc::clone(&live.handles.term))
        else {
            continue;
        };
        let capture = async {
            let term = term.lock_owned().await;
            tokio::task::spawn_blocking(move || crate::session_frame::capture(&term, 0)).await
        };
        if let Ok(Ok(Ok(frame))) = tokio::time::timeout(Duration::from_secs(1), capture).await {
            previews.push(Preview { session_id: id.to_full_string(), frame });
        }
    }
    previews
}
