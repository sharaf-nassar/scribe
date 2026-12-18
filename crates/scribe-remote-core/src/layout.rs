//! How a host's windows are divided: workspaces side by side, tabs in each
//! workspace, panes in each tab. Read-only description for a session picker;
//! nothing here can change a window.

use serde::{Deserialize, Serialize};

/// Bounds a hostile or corrupt layout cannot exceed before it is used.
pub const MAX_WINDOWS: usize = 32;
pub const MAX_PANES: usize = 512;
const MAX_DEPTH: usize = 24;

/// How a split divides its area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    /// First on the left, second on the right.
    SideBySide,
    /// First on top, second below.
    Stacked,
}

/// One terminal pane and the grid it currently shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pane {
    pub session_id: String,
    pub columns: u16,
    pub rows: u16,
    /// The host's cell size in pixels, used only to estimate proportions.
    pub cell_width: u16,
    pub cell_height: u16,
}

/// The panes of one tab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PaneNode {
    Pane(Pane),
    Split { axis: Axis, ratio: f32, first: Box<PaneNode>, second: Box<PaneNode> },
}

/// One workspace: an ordered set of tabs, one of them showing on the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: String,
    pub name: Option<String>,
    /// `#rrggbb`, the colour the host marks this workspace with.
    pub accent: String,
    pub tabs: Vec<PaneNode>,
    pub active_tab: u16,
}

/// The workspaces of one window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceNode {
    Workspace(Workspace),
    Split { axis: Axis, ratio: f32, first: Box<WorkspaceNode>, second: Box<WorkspaceNode> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub window_id: String,
    pub root: WorkspaceNode,
}

/// A rectangle in fractions of its container, origin at the top left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    const FULL: Self = Self { left: 0.0, top: 0.0, width: 1.0, height: 1.0 };

    fn split(self, axis: Axis, ratio: f32) -> (Self, Self) {
        let ratio = if ratio.is_finite() { ratio.clamp(0.05, 0.95) } else { 0.5 };
        match axis {
            Axis::SideBySide => {
                let first = self.width * ratio;
                (
                    Self { width: first, ..self },
                    Self { left: self.left + first, width: self.width - first, ..self },
                )
            }
            Axis::Stacked => {
                let first = self.height * ratio;
                (
                    Self { height: first, ..self },
                    Self { top: self.top + first, height: self.height - first, ..self },
                )
            }
        }
    }
}

/// A pane placed inside its workspace's content area.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedPane {
    pub pane: Pane,
    pub area: Rect,
}

/// A workspace placed inside its window, each tab already laid out.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedWorkspace {
    pub workspace_id: String,
    pub name: Option<String>,
    pub accent: String,
    pub area: Rect,
    pub tabs: Vec<Vec<PlacedPane>>,
    pub active_tab: usize,
}

/// A window as rectangles, ready to draw at any size.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedWindow {
    pub window_id: String,
    /// Width over height, estimated from the panes' grids.
    pub aspect: f32,
    pub workspaces: Vec<PlacedWorkspace>,
}

impl Window {
    /// Whether this layout is small and shallow enough to lay out.
    #[must_use]
    pub fn valid(&self) -> bool {
        let mut panes = 0;
        workspace_valid(&self.root, 0, &mut panes) && panes <= MAX_PANES
    }

    /// Lay the window out. Call only on a [`valid`](Self::valid) layout.
    #[must_use]
    pub fn place(&self) -> PlacedWindow {
        let mut workspaces = Vec::new();
        place_workspaces(&self.root, Rect::FULL, &mut workspaces);
        let (width, height) = workspace_extent(&self.root);
        // An estimate can be wild for a window with no panes or a tiny grid.
        let aspect =
            if width > 0.0 && height > 0.0 { (width / height).clamp(0.6, 3.2) } else { 1.6 };
        PlacedWindow { window_id: self.window_id.clone(), aspect, workspaces }
    }
}

fn workspace_valid(node: &WorkspaceNode, depth: usize, panes: &mut usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    match node {
        WorkspaceNode::Workspace(workspace) => {
            usize::from(workspace.active_tab) < workspace.tabs.len().max(1)
                && workspace.tabs.iter().all(|tab| pane_valid(tab, 0, panes))
        }
        WorkspaceNode::Split { first, second, .. } => {
            workspace_valid(first, depth + 1, panes) && workspace_valid(second, depth + 1, panes)
        }
    }
}

fn pane_valid(node: &PaneNode, depth: usize, panes: &mut usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    match node {
        PaneNode::Pane(_) => {
            *panes += 1;
            *panes <= MAX_PANES
        }
        PaneNode::Split { first, second, .. } => {
            pane_valid(first, depth + 1, panes) && pane_valid(second, depth + 1, panes)
        }
    }
}

fn place_workspaces(node: &WorkspaceNode, area: Rect, out: &mut Vec<PlacedWorkspace>) {
    match node {
        WorkspaceNode::Workspace(workspace) => out.push(PlacedWorkspace {
            workspace_id: workspace.id.clone(),
            name: workspace.name.clone(),
            accent: workspace.accent.clone(),
            area,
            tabs: workspace
                .tabs
                .iter()
                .map(|tab| {
                    let mut panes = Vec::new();
                    place_panes(tab, Rect::FULL, &mut panes);
                    panes
                })
                .collect(),
            active_tab: usize::from(workspace.active_tab),
        }),
        WorkspaceNode::Split { axis, ratio, first, second } => {
            let (left, right) = area.split(*axis, *ratio);
            place_workspaces(first, left, out);
            place_workspaces(second, right, out);
        }
    }
}

fn place_panes(node: &PaneNode, area: Rect, out: &mut Vec<PlacedPane>) {
    match node {
        PaneNode::Pane(pane) => out.push(PlacedPane { pane: pane.clone(), area }),
        PaneNode::Split { axis, ratio, first, second } => {
            let (left, right) = area.split(*axis, *ratio);
            place_panes(first, left, out);
            place_panes(second, right, out);
        }
    }
}

/// Combine two extents the way a split arranges them.
fn join(axis: Axis, first: (f32, f32), second: (f32, f32)) -> (f32, f32) {
    match axis {
        Axis::SideBySide => (first.0 + second.0, first.1.max(second.1)),
        Axis::Stacked => (first.0.max(second.0), first.1 + second.1),
    }
}

fn pane_extent(node: &PaneNode) -> (f32, f32) {
    match node {
        PaneNode::Pane(pane) => (
            f32::from(pane.columns) * f32::from(pane.cell_width.max(1)),
            f32::from(pane.rows) * f32::from(pane.cell_height.max(1)),
        ),
        PaneNode::Split { axis, first, second, .. } => {
            join(*axis, pane_extent(first), pane_extent(second))
        }
    }
}

fn workspace_extent(node: &WorkspaceNode) -> (f32, f32) {
    match node {
        WorkspaceNode::Workspace(workspace) => workspace
            .tabs
            .get(usize::from(workspace.active_tab))
            .or_else(|| workspace.tabs.first())
            .map_or((0.0, 0.0), pane_extent),
        WorkspaceNode::Split { axis, first, second, .. } => {
            join(*axis, workspace_extent(first), workspace_extent(second))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(id: &str, columns: u16, rows: u16) -> PaneNode {
        PaneNode::Pane(Pane {
            session_id: id.into(),
            columns,
            rows,
            cell_width: 8,
            cell_height: 16,
        })
    }

    fn workspace(id: &str, tabs: Vec<PaneNode>, active_tab: u16) -> WorkspaceNode {
        WorkspaceNode::Workspace(Workspace {
            id: id.into(),
            name: Some(id.into()),
            accent: "#a78bfa".into(),
            tabs,
            active_tab,
        })
    }

    #[test]
    fn a_window_places_workspaces_and_each_tabs_panes_by_their_split_ratios() {
        let window = Window {
            window_id: "w".into(),
            root: WorkspaceNode::Split {
                axis: Axis::SideBySide,
                ratio: 0.25,
                first: Box::new(workspace("left", vec![pane("a", 50, 60)], 0)),
                second: Box::new(workspace(
                    "right",
                    vec![
                        pane("b", 150, 60),
                        PaneNode::Split {
                            axis: Axis::Stacked,
                            ratio: 0.5,
                            first: Box::new(pane("c", 150, 30)),
                            second: Box::new(pane("d", 150, 30)),
                        },
                    ],
                    1,
                )),
            },
        };
        assert!(window.valid());
        let placed = window.place();
        let [left, right] = placed.workspaces.as_slice() else { panic!("two workspaces") };
        assert_eq!(left.area, Rect { left: 0.0, top: 0.0, width: 0.25, height: 1.0 });
        assert_eq!(right.area, Rect { left: 0.25, top: 0.0, width: 0.75, height: 1.0 });
        assert_eq!(right.active_tab, 1);
        // Panes are placed inside their own workspace, not the window.
        let [top, bottom] = right.tabs[1].as_slice() else { panic!("two panes") };
        assert_eq!(top.area, Rect { left: 0.0, top: 0.0, width: 1.0, height: 0.5 });
        assert_eq!(bottom.area, Rect { left: 0.0, top: 0.5, width: 1.0, height: 0.5 });
        assert_eq!(bottom.pane.session_id, "d");
        // 200 columns of 8 px over 60 rows of 16 px.
        assert!((placed.aspect - 1600.0 / 960.0).abs() < 1e-4);
    }

    #[test]
    fn a_layout_that_is_too_deep_or_names_a_missing_tab_is_rejected() {
        let mut deep = pane("a", 80, 24);
        for _ in 0..=MAX_DEPTH {
            deep = PaneNode::Split {
                axis: Axis::Stacked,
                ratio: 0.5,
                first: Box::new(deep),
                second: Box::new(pane("b", 80, 24)),
            };
        }
        let window = |root| Window { window_id: "w".into(), root };
        assert!(!window(workspace("deep", vec![deep], 0)).valid());
        assert!(!window(workspace("tab", vec![pane("a", 80, 24)], 3)).valid());
        // A split ratio that is not a number still lays out, down the middle.
        let odd = window(WorkspaceNode::Split {
            axis: Axis::Stacked,
            ratio: f32::NAN,
            first: Box::new(workspace("a", vec![pane("a", 80, 24)], 0)),
            second: Box::new(workspace("b", vec![pane("b", 80, 24)], 0)),
        });
        assert!(odd.valid());
        assert!((odd.place().workspaces[1].area.top - 0.5).abs() < f32::EPSILON);
    }
}
