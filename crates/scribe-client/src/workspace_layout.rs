//! The window level of the layout: how the viewport divides into workspace
//! regions.
//!
//! [`WindowLayout`] holds the region topology, and each region a
//! [`WorkspaceSlot`] with that workspace's metadata (name, accent, project
//! root). It holds no tabs and no panes: a region's tabs live in
//! `TabSessions` and each tab's pane split in `PaneShell`'s per-tab trees.
//! A cold-restart snapshot carries its tabs beside the layout, in
//! `restore_replay::TabDrafts`.

use std::collections::{HashMap, HashSet};

use scribe_common::ids::{SessionId, WorkspaceId};
use scribe_common::protocol::{
    LayoutDirection, PaneTreeNode, WorkspaceTreeEdge, WorkspaceTreeError, WorkspaceTreeNode,
};

use crate::divider;
use crate::layout::{
    FocusDirection, LayoutNode, PaneId, Rect, SplitDirection, SplitNode, SplitView, alloc_pane_id,
    candidate_distance, clamp_ratio, equalize, first_leaf, set_ratio_between,
    wrapped_candidate_distance,
};
use crate::workspace_drag::WorkspaceDropZone;

/// Fallback accent colour for new workspaces when no theme is available.
const FALLBACK_ACCENT: [f32; 4] = [0.0, 0.8, 0.7, 1.0];

// ---------------------------------------------------------------------------
// Top-level window layout
// ---------------------------------------------------------------------------

/// Top-level layout: splits the window into workspace regions.
pub struct WindowLayout {
    root: WindowNode,
    focused_workspace: WorkspaceId,
}

/// A node in the window-level split tree.
pub enum WindowNode {
    /// A single workspace region.
    Workspace(WorkspaceSlot),
    /// A split dividing space between two workspace sub-trees.
    Split { direction: SplitDirection, ratio: f32, first: Box<WindowNode>, second: Box<WindowNode> },
}

/// The window tree's leaves are whole slots; the split rules it shares with
/// the pane tree only need the workspace id that names one.
impl SplitNode for WindowNode {
    type LeafId = WorkspaceId;

    fn view(&self) -> SplitView<'_, Self> {
        match self {
            Self::Workspace(slot) => SplitView::Leaf(slot.workspace_id),
            Self::Split { first, second, .. } => SplitView::Split(first, second),
        }
    }

    fn split_mut(&mut self) -> Option<(&mut f32, &mut Self, &mut Self)> {
        match self {
            Self::Workspace(_) => None,
            Self::Split { ratio, first, second, .. } => Some((ratio, first, second)),
        }
    }
}

// ---------------------------------------------------------------------------
// Workspace slot
// ---------------------------------------------------------------------------

/// One workspace region of the window.
pub struct WorkspaceSlot {
    pub workspace_id: WorkspaceId,
    pub accent_color: [f32; 4],
    pub name: Option<String>,
    /// Absolute path to the project directory (root + first CWD component).
    /// Set by the server when a session CWD matches a configured workspace root.
    pub project_root: Option<std::path::PathBuf>,
}

// ---------------------------------------------------------------------------
// WindowLayout implementation
// ---------------------------------------------------------------------------

impl WindowLayout {
    /// Create a new window layout containing a single empty workspace.
    ///
    /// `accent` overrides the workspace accent colour; pass `None` to use a
    /// built-in fallback.
    pub fn new(workspace_id: WorkspaceId, accent: Option<[f32; 4]>) -> Self {
        let slot = WorkspaceSlot {
            workspace_id,
            accent_color: accent.unwrap_or(FALLBACK_ACCENT),
            name: None,
            project_root: None,
        };
        Self { root: WindowNode::Workspace(slot), focused_workspace: workspace_id }
    }

    /// Reconstruct a `WindowLayout` from a serialised workspace tree.
    ///
    /// Walks the `WorkspaceTreeNode` recursively, creating empty
    /// `WorkspaceSlot` leaves with fallback accent colours.  The caller
    /// is responsible for populating tabs and setting the correct accent
    /// colours via `WorkspaceInfo` messages afterwards.
    ///
    /// Focus is set to the first workspace leaf found in the tree.
    pub fn from_tree(tree: &WorkspaceTreeNode) -> Self {
        let root = node_from_tree(tree);
        let mut ids = Vec::new();
        collect_workspace_ids(&root, &mut ids);
        let focused = ids.into_iter().next().unwrap_or_else(WorkspaceId::new);
        Self { root, focused_workspace: focused }
    }

    /// Serialise the region topology to a `WorkspaceTreeNode`.
    ///
    /// Every leaf is tab-less: whoever reports or saves the tree fills the
    /// leaves from where the tabs live.
    pub fn to_tree(&self) -> WorkspaceTreeNode {
        node_topology_to_tree(&self.root)
    }

    /// Return all workspace IDs in tree order (left-to-right depth-first).
    pub fn workspace_ids_in_order(&self) -> Vec<WorkspaceId> {
        let mut ids = Vec::new();
        collect_workspace_ids(&self.root, &mut ids);
        ids
    }

    /// Return the focused workspace ID.
    pub const fn focused_workspace_id(&self) -> WorkspaceId {
        self.focused_workspace
    }

    /// Set the focused workspace. No-op if the ID is already focused.
    pub fn set_focused_workspace(&mut self, id: WorkspaceId) {
        self.focused_workspace = id;
    }

    /// Remove an empty workspace from the layout tree.
    ///
    /// The workspace's sibling is promoted in place of the split node. If the
    /// removed workspace was focused, focus moves to the first remaining
    /// workspace. Returns `true` if the workspace was removed.
    ///
    /// Does nothing (returns `false`) if the workspace is the only one in the
    /// tree — there must always be at least one workspace.
    pub fn remove_workspace(&mut self, workspace_id: WorkspaceId) -> bool {
        // Don't remove the last workspace.
        if matches!(self.root, WindowNode::Workspace(_)) {
            return false;
        }

        if !remove_workspace_node(&mut self.root, workspace_id) {
            return false;
        }

        // If we removed the focused workspace, pick a new focus target.
        if self.focused_workspace == workspace_id {
            let mut ids = Vec::new();
            collect_workspace_ids(&self.root, &mut ids);
            if let Some(&first) = ids.first() {
                self.focused_workspace = first;
            }
        }

        true
    }

    /// Count the total number of workspace leaves in the tree.
    pub fn workspace_count(&self) -> usize {
        count_workspaces(&self.root)
    }

    /// Find the workspace in the given direction from the currently focused workspace.
    ///
    /// Uses the same spatial rect algorithm as pane directional focus:
    /// finds the nearest workspace whose rect is past the current workspace's
    /// edge in the movement direction, with perpendicular axis overlap. If no
    /// direct neighbor exists, focus wraps to the opposite edge while keeping
    /// the same overlap rule.
    pub fn find_workspace_in_direction(
        &self,
        direction: FocusDirection,
        viewport: Rect,
    ) -> Option<WorkspaceId> {
        self.find_workspace_in_direction_no_wrap(direction, viewport).or_else(|| {
            let rects = self.compute_workspace_rects(viewport);
            let current_rect = rects
                .iter()
                .find(|(id, _)| *id == self.focused_workspace)
                .map(|(_, rect)| *rect)?;
            wrapped_workspace_candidate_in_direction(
                current_rect,
                self.focused_workspace,
                direction,
                viewport,
                &rects,
            )
        })
    }

    /// Find the nearest workspace in `direction` without wrapping at an edge.
    ///
    /// Palette workspace moves use this version so an edge command remains a
    /// no-op instead of moving the focused region across the window.
    pub fn find_workspace_in_direction_no_wrap(
        &self,
        direction: FocusDirection,
        viewport: Rect,
    ) -> Option<WorkspaceId> {
        let rects = self.compute_workspace_rects(viewport);
        let current_rect =
            rects.iter().find(|(id, _)| *id == self.focused_workspace).map(|(_, rect)| *rect)?;
        best_workspace_candidate_in_direction(
            current_rect,
            self.focused_workspace,
            direction,
            &rects,
        )
    }

    /// Move the focused workspace to the far edge of its nearest neighbour.
    ///
    /// This uses the same extract/insert path as a directional workspace-pill
    /// drop. With no non-wrapping neighbour, it leaves the tree untouched.
    pub fn move_focused_workspace_in_direction(
        &mut self,
        direction: FocusDirection,
        viewport: Rect,
    ) -> Result<bool, WorkspaceTreeError> {
        let source_workspace_id = self.focused_workspace;
        let Some(target_workspace_id) =
            self.find_workspace_in_direction_no_wrap(direction, viewport)
        else {
            return Ok(false);
        };
        self.rearrange_workspace(
            source_workspace_id,
            target_workspace_id,
            workspace_drop_zone_for_direction(direction),
        )
    }

    /// Compute the pixel rect for each workspace leaf, given the full viewport.
    pub fn compute_workspace_rects(&self, viewport: Rect) -> Vec<(WorkspaceId, Rect)> {
        let mut out = Vec::new();
        collect_workspace_rects(&self.root, viewport, &mut out);
        out
    }

    /// Replace the ID of an existing workspace in the tree.
    ///
    /// Updates `focused_workspace` if the old ID was focused.  Returns `true`
    /// if the workspace was found and renamed.
    pub fn set_workspace_id(&mut self, old_id: WorkspaceId, new_id: WorkspaceId) -> bool {
        let Some(ws) = self.find_workspace_mut(old_id) else {
            return false;
        };
        ws.workspace_id = new_id;
        if self.focused_workspace == old_id {
            self.focused_workspace = new_id;
        }
        true
    }

    /// Split the focused workspace region, creating a new workspace alongside
    /// it, then re-equalize all region ratios so every region rebalances to
    /// equal space.
    ///
    /// Returns the new workspace ID, or `None` if the focused workspace was
    /// not found in the tree. Restoration goes through [`Self::from_tree`]
    /// instead, which preserves ratios.
    pub fn split_workspace(
        &mut self,
        direction: SplitDirection,
        accent: Option<[f32; 4]>,
    ) -> Option<WorkspaceId> {
        let new_id = WorkspaceId::new();
        let new_slot = WorkspaceSlot {
            workspace_id: new_id,
            accent_color: accent.unwrap_or(FALLBACK_ACCENT),
            name: None,
            project_root: None,
        };

        if split_workspace_node(&mut self.root, self.focused_workspace, direction, new_slot).is_ok()
        {
            self.equalize_all_workspace_ratios();
            self.focused_workspace = new_id;
            Some(new_id)
        } else {
            None
        }
    }

    /// Find a workspace slot by ID (immutable).
    pub fn find_workspace(&self, id: WorkspaceId) -> Option<&WorkspaceSlot> {
        find_workspace_in(&self.root, id)
    }

    /// Find a workspace slot by ID (mutable).
    pub fn find_workspace_mut(&mut self, id: WorkspaceId) -> Option<&mut WorkspaceSlot> {
        find_workspace_in_mut(&mut self.root, id)
    }

    /// Rearrange one workspace through the shared protocol-tree operations.
    ///
    /// Edge drops extract and reinsert the source leaf, re-equalizing ratios;
    /// center drops exchange leaves in place and preserve every ratio. The
    /// client-owned slots are then lowered back onto the edited topology so
    /// each workspace's metadata stays attached to its workspace ID.
    pub fn rearrange_workspace(
        &mut self,
        source_workspace_id: WorkspaceId,
        target_workspace_id: WorkspaceId,
        zone: WorkspaceDropZone,
    ) -> Result<bool, WorkspaceTreeError> {
        if source_workspace_id == target_workspace_id {
            return Ok(false);
        }
        let mut topology = node_topology_to_tree(&self.root);
        match zone {
            WorkspaceDropZone::Center => {
                topology.swap_workspaces(source_workspace_id, target_workspace_id)?;
            }
            WorkspaceDropZone::Left
            | WorkspaceDropZone::Right
            | WorkspaceDropZone::Top
            | WorkspaceDropZone::Bottom => {
                let source = topology.extract_workspace(source_workspace_id)?;
                let Some(edge) = workspace_tree_edge(zone) else {
                    return Ok(false);
                };
                topology.insert_workspace_at_edge(target_workspace_id, edge, source)?;
            }
        }
        self.replace_topology(&topology);
        // A successful direct-manipulation move keeps the moved region active;
        // its per-region focused pane and active tab are preserved separately.
        self.focused_workspace = source_workspace_id;
        Ok(true)
    }

    fn replace_topology(&mut self, topology: &WorkspaceTreeNode) {
        let current_ids: HashSet<_> = self.workspace_ids_in_order().into_iter().collect();
        let mut replacement_ids = HashSet::new();
        collect_workspace_tree_ids(topology, &mut replacement_ids);
        assert_eq!(
            current_ids, replacement_ids,
            "workspace topology replacement must preserve the exact leaf set"
        );

        let placeholder = empty_workspace_slot(self.focused_workspace);
        let old_root = std::mem::replace(&mut self.root, WindowNode::Workspace(placeholder));
        let mut slots = HashMap::new();
        collect_workspace_slots(old_root, &mut slots);
        self.root = node_from_topology_with_slots(topology, &mut slots);
        debug_assert!(slots.is_empty());
    }
}

fn workspace_tree_edge(zone: WorkspaceDropZone) -> Option<WorkspaceTreeEdge> {
    match zone {
        WorkspaceDropZone::Left => Some(WorkspaceTreeEdge::Left),
        WorkspaceDropZone::Right => Some(WorkspaceTreeEdge::Right),
        WorkspaceDropZone::Top => Some(WorkspaceTreeEdge::Top),
        WorkspaceDropZone::Bottom => Some(WorkspaceTreeEdge::Bottom),
        WorkspaceDropZone::Center => None,
    }
}

fn workspace_drop_zone_for_direction(direction: FocusDirection) -> WorkspaceDropZone {
    match direction {
        FocusDirection::Left => WorkspaceDropZone::Left,
        FocusDirection::Right => WorkspaceDropZone::Right,
        FocusDirection::Up => WorkspaceDropZone::Top,
        FocusDirection::Down => WorkspaceDropZone::Bottom,
    }
}

/// Feedback for a directional workspace-move command at a window edge.
pub const fn workspace_move_no_neighbor_message(direction: FocusDirection) -> &'static str {
    match direction {
        FocusDirection::Left => "No workspace to the left",
        FocusDirection::Right => "No workspace to the right",
        FocusDirection::Up => "No workspace above",
        FocusDirection::Down => "No workspace below",
    }
}

fn empty_workspace_slot(workspace_id: WorkspaceId) -> WorkspaceSlot {
    WorkspaceSlot { workspace_id, accent_color: FALLBACK_ACCENT, name: None, project_root: None }
}

fn collect_workspace_tree_ids(node: &WorkspaceTreeNode, out: &mut HashSet<WorkspaceId>) {
    match node {
        WorkspaceTreeNode::Leaf { workspace_id, .. } => {
            assert!(out.insert(*workspace_id), "workspace topology contains a duplicate leaf");
        }
        WorkspaceTreeNode::Split { first, second, .. } => {
            collect_workspace_tree_ids(first, out);
            collect_workspace_tree_ids(second, out);
        }
    }
}

fn collect_workspace_slots(node: WindowNode, out: &mut HashMap<WorkspaceId, WorkspaceSlot>) {
    match node {
        WindowNode::Workspace(slot) => {
            let previous = out.insert(slot.workspace_id, slot);
            debug_assert!(previous.is_none());
        }
        WindowNode::Split { first, second, .. } => {
            collect_workspace_slots(*first, out);
            collect_workspace_slots(*second, out);
        }
    }
}

fn node_from_topology_with_slots(
    topology: &WorkspaceTreeNode,
    slots: &mut HashMap<WorkspaceId, WorkspaceSlot>,
) -> WindowNode {
    match topology {
        WorkspaceTreeNode::Leaf { workspace_id, .. } => {
            let slot = slots.remove(workspace_id);
            assert!(slot.is_some(), "validated workspace slot must exist");
            WindowNode::Workspace(slot.unwrap_or_else(|| empty_workspace_slot(*workspace_id)))
        }
        WorkspaceTreeNode::Split { direction, ratio, first, second } => WindowNode::Split {
            direction: direction_from_protocol(*direction),
            ratio: *ratio,
            first: Box::new(node_from_topology_with_slots(first, slots)),
            second: Box::new(node_from_topology_with_slots(second, slots)),
        },
    }
}

// ---------------------------------------------------------------------------
// Recursive helpers
// ---------------------------------------------------------------------------

/// Collect all workspace IDs in tree order (left-to-right / top-to-bottom).
fn collect_workspace_ids(node: &WindowNode, out: &mut Vec<WorkspaceId>) {
    match node {
        WindowNode::Workspace(slot) => out.push(slot.workspace_id),
        WindowNode::Split { first, second, .. } => {
            collect_workspace_ids(first, out);
            collect_workspace_ids(second, out);
        }
    }
}

/// Count workspace leaves in a window node tree.
fn count_workspaces(node: &WindowNode) -> usize {
    match node {
        WindowNode::Workspace(_) => 1,
        WindowNode::Split { first, second, .. } => {
            count_workspaces(first) + count_workspaces(second)
        }
    }
}

/// Recursively compute rects for all workspace leaves.
fn collect_workspace_rects(node: &WindowNode, rect: Rect, out: &mut Vec<(WorkspaceId, Rect)>) {
    match node {
        WindowNode::Workspace(slot) => out.push((slot.workspace_id, rect)),
        WindowNode::Split { direction, ratio, first, second } => {
            let (r1, r2) = rect.split(*direction, *ratio);
            collect_workspace_rects(first, r1, out);
            collect_workspace_rects(second, r2, out);
        }
    }
}

/// Recursively find a workspace slot by ID.
fn find_workspace_in(node: &WindowNode, id: WorkspaceId) -> Option<&WorkspaceSlot> {
    match node {
        WindowNode::Workspace(slot) if slot.workspace_id == id => Some(slot),
        WindowNode::Workspace(_) => None,
        WindowNode::Split { first, second, .. } => {
            find_workspace_in(first, id).or_else(|| find_workspace_in(second, id))
        }
    }
}

/// Recursively find a mutable workspace slot by ID.
fn find_workspace_in_mut(node: &mut WindowNode, id: WorkspaceId) -> Option<&mut WorkspaceSlot> {
    match node {
        WindowNode::Workspace(slot) if slot.workspace_id == id => Some(slot),
        WindowNode::Workspace(_) => None,
        WindowNode::Split { first, second, .. } => {
            // Try first subtree, then second.
            if let Some(slot) = find_workspace_in_mut(first, id) {
                return Some(slot);
            }
            find_workspace_in_mut(second, id)
        }
    }
}

/// Replace the workspace leaf matching `target_id` with a split node
/// containing the original workspace and a new workspace slot.
///
/// Returns `Ok(())` if the target was found and split, or
/// `Err(new_slot)` if the target was not found (returning ownership of
/// the unused slot so the caller can try another subtree).
fn split_workspace_node(
    node: &mut WindowNode,
    target_id: WorkspaceId,
    direction: SplitDirection,
    new_slot: WorkspaceSlot,
) -> Result<(), Box<WorkspaceSlot>> {
    match node {
        WindowNode::Workspace(slot) if slot.workspace_id == target_id => {
            // Take ownership of the current node and replace it with a split.
            let old_node = std::mem::replace(
                node,
                // Temporary placeholder; overwritten immediately below.
                WindowNode::Workspace(WorkspaceSlot {
                    workspace_id: target_id,
                    accent_color: FALLBACK_ACCENT,
                    name: None,
                    project_root: None,
                }),
            );
            *node = WindowNode::Split {
                direction,
                ratio: 0.5,
                first: Box::new(old_node),
                second: Box::new(WindowNode::Workspace(new_slot)),
            };
            Ok(())
        }
        WindowNode::Workspace(_) => Err(Box::new(new_slot)),
        WindowNode::Split { first, second, .. } => {
            let new_slot = match split_workspace_node(first, target_id, direction, new_slot) {
                Ok(()) => return Ok(()),
                Err(slot) => *slot,
            };
            split_workspace_node(second, target_id, direction, new_slot)
        }
    }
}

/// Remove a workspace leaf from the tree by promoting its sibling.
///
/// When a split contains the target as one child, the entire split node is
/// replaced by the other child. Returns `true` if the workspace was found
/// and removed.
fn remove_workspace_node(node: &mut WindowNode, target_id: WorkspaceId) -> bool {
    let WindowNode::Split { first, second, .. } = node else {
        return false;
    };

    // Check if `first` is the target leaf.
    if matches!(first.as_ref(), WindowNode::Workspace(s) if s.workspace_id == target_id) {
        // Promote second child in place of this split.
        let promoted = std::mem::replace(
            second.as_mut(),
            WindowNode::Workspace(WorkspaceSlot {
                workspace_id: target_id,
                accent_color: FALLBACK_ACCENT,
                name: None,
                project_root: None,
            }),
        );
        *node = promoted;
        return true;
    }

    // Check if `second` is the target leaf.
    if matches!(second.as_ref(), WindowNode::Workspace(s) if s.workspace_id == target_id) {
        let promoted = std::mem::replace(
            first.as_mut(),
            WindowNode::Workspace(WorkspaceSlot {
                workspace_id: target_id,
                accent_color: FALLBACK_ACCENT,
                name: None,
                project_root: None,
            }),
        );
        *node = promoted;
        return true;
    }

    // Recurse into children.
    remove_workspace_node(first, target_id) || remove_workspace_node(second, target_id)
}

// ---------------------------------------------------------------------------
// Tree serialisation / deserialisation helpers
// ---------------------------------------------------------------------------

/// Convert a `LayoutDirection` (protocol) to a `SplitDirection` (client).
fn direction_from_protocol(d: LayoutDirection) -> SplitDirection {
    match d {
        LayoutDirection::Horizontal => SplitDirection::Horizontal,
        LayoutDirection::Vertical => SplitDirection::Vertical,
    }
}

/// Convert a `SplitDirection` (client) to a `LayoutDirection` (protocol).
fn direction_to_protocol(d: SplitDirection) -> LayoutDirection {
    match d {
        SplitDirection::Horizontal => LayoutDirection::Horizontal,
        SplitDirection::Vertical => LayoutDirection::Vertical,
    }
}

/// Recursively build a `WindowNode` tree from a `WorkspaceTreeNode`.
fn node_from_tree(tree: &WorkspaceTreeNode) -> WindowNode {
    match tree {
        WorkspaceTreeNode::Leaf { workspace_id, .. } => WindowNode::Workspace(WorkspaceSlot {
            workspace_id: *workspace_id,
            accent_color: FALLBACK_ACCENT,
            name: None,
            project_root: None,
        }),
        WorkspaceTreeNode::Split { direction, ratio, first, second } => WindowNode::Split {
            direction: direction_from_protocol(*direction),
            ratio: clamp_ratio(*ratio),
            first: Box::new(node_from_tree(first)),
            second: Box::new(node_from_tree(second)),
        },
    }
}

fn node_topology_to_tree(node: &WindowNode) -> WorkspaceTreeNode {
    match node {
        WindowNode::Workspace(slot) => WorkspaceTreeNode::Leaf {
            workspace_id: slot.workspace_id,
            session_ids: Vec::new(),
            pane_trees: Vec::new(),
            active_tab_index: 0,
        },
        WindowNode::Split { direction, ratio, first, second } => WorkspaceTreeNode::Split {
            direction: direction_to_protocol(*direction),
            ratio: *ratio,
            first: Box::new(node_topology_to_tree(first)),
            second: Box::new(node_topology_to_tree(second)),
        },
    }
}

/// Convert a `PaneTreeNode` to a `LayoutNode`, allocating new `PaneId`s.
///
/// Returns the layout node and a parallel list of `(SessionId, PaneId)` pairs
/// in depth-first order. Public because the running shell rebuilds its pane
/// trees from the server's persisted workspace tree on a hot reconnect, which
/// needs the same wire→layout lowering the tab restore path uses.
pub fn pane_tree_to_layout_node(tree: &PaneTreeNode) -> (LayoutNode, Vec<(SessionId, PaneId)>) {
    match tree {
        PaneTreeNode::Leaf { session_id } => {
            let pane_id = alloc_pane_id();
            (LayoutNode::Leaf(pane_id), vec![(*session_id, pane_id)])
        }
        PaneTreeNode::Split { direction, ratio, first, second } => {
            let (first_node, mut pairs) = pane_tree_to_layout_node(first);
            let (second_node, second_pairs) = pane_tree_to_layout_node(second);
            pairs.extend(second_pairs);
            (
                LayoutNode::Split {
                    direction: direction_from_protocol(*direction),
                    ratio: clamp_ratio(*ratio),
                    first: Box::new(first_node),
                    second: Box::new(second_node),
                },
                pairs,
            )
        }
    }
}

// ---------------------------------------------------------------------------
// Workspace divider support
// ---------------------------------------------------------------------------

// A workspace divider is the same seam a pane divider is, one level up: its
// line, its pointer target and its drag-to-ratio math are `crate::divider`'s.

/// A divider between two workspace regions, positioned in pixel coordinates.
pub struct WorkspaceDivider {
    /// Pixel rect of the divider line.
    pub rect: Rect,
    /// The direction of the split that created this divider.
    pub direction: SplitDirection,
    /// First workspace leaf ID in the first subtree.
    pub first_workspace: WorkspaceId,
    /// First workspace leaf ID in the second subtree.
    pub second_workspace: WorkspaceId,
    /// The rect of the parent split node that contains this divider.
    pub parent_rect: Rect,
}

/// State for an in-progress workspace divider drag.
#[derive(Clone, Copy)]
pub struct WorkspaceDividerDrag {
    /// First workspace leaf in the first subtree of the dragged split.
    pub first_workspace: WorkspaceId,
    /// First workspace leaf in the second subtree of the dragged split.
    pub second_workspace: WorkspaceId,
    /// The direction of the split.
    pub direction: SplitDirection,
    /// The total extent (width or height) of the parent area.
    pub parent_extent: f32,
    /// Pixel position of the parent area origin (x or y).
    pub parent_origin: f32,
}

/// Hit-test: check if a mouse position hits any workspace divider.
///
/// Returns a reference to the matching `WorkspaceDivider` if found.
pub fn hit_test_workspace_divider(
    dividers: &[WorkspaceDivider],
    mouse_x: f32,
    mouse_y: f32,
) -> Option<&WorkspaceDivider> {
    dividers.iter().find(|d| is_within_workspace_divider(d, mouse_x, mouse_y))
}

/// Return the full pointer target around a workspace divider line.
pub fn workspace_divider_hit_rect(divider: &WorkspaceDivider) -> Rect {
    divider::hit_rect(&divider.rect)
}

/// Create a `WorkspaceDividerDrag` from a workspace divider.
pub fn start_workspace_drag(divider: &WorkspaceDivider) -> WorkspaceDividerDrag {
    let (parent_extent, parent_origin) = divider.parent_rect.along(divider.direction);
    WorkspaceDividerDrag {
        first_workspace: divider.first_workspace,
        second_workspace: divider.second_workspace,
        direction: divider.direction,
        parent_extent,
        parent_origin,
    }
}

/// Compute a new split ratio from a workspace drag position.
///
/// `mouse_pos` is the x or y coordinate depending on direction.
pub fn workspace_drag_ratio(drag: &WorkspaceDividerDrag, mouse_pos: f32) -> f32 {
    divider::ratio_at(drag.parent_extent, drag.parent_origin, mouse_pos)
}

impl WindowLayout {
    /// Collect all workspace divider rects given the full viewport.
    pub fn collect_workspace_dividers(&self, viewport: Rect) -> Vec<WorkspaceDivider> {
        let mut out = Vec::new();
        collect_workspace_dividers_inner(&self.root, viewport, &mut out);
        out
    }

    /// Find the split node whose first subtree contains `first_ws` and whose
    /// second subtree contains `second_ws`, then update its ratio to
    /// `new_ratio`, clamped to [0.1, 0.9].
    ///
    /// Using both workspace IDs ensures the correct split is found even when
    /// the same leaf appears as the first leaf of nested splits.
    ///
    /// Returns `true` if the split was found and the ratio updated.
    pub fn set_workspace_ratio(
        &mut self,
        first_ws: WorkspaceId,
        second_ws: WorkspaceId,
        new_ratio: f32,
    ) -> bool {
        set_ratio_between(&mut self.root, first_ws, second_ws, new_ratio)
    }

    /// Reset every split ratio so all workspace regions get equal space,
    /// weighting each split by the leaf count on either side.
    pub fn equalize_all_workspace_ratios(&mut self) {
        equalize(&mut self.root);
    }
}

/// Recursively collect workspace dividers from the window node tree.
fn collect_workspace_dividers_inner(
    node: &WindowNode,
    rect: Rect,
    out: &mut Vec<WorkspaceDivider>,
) {
    let WindowNode::Split { direction, ratio, first, second } = node else {
        return;
    };

    let (r1, r2) = rect.split(*direction, *ratio);

    let divider_rect = divider::divider_rect_between(&r1, *direction);
    let first_workspace = first_leaf(&**first);
    let second_workspace = first_leaf(&**second);

    out.push(WorkspaceDivider {
        rect: divider_rect,
        direction: *direction,
        first_workspace,
        second_workspace,
        parent_rect: rect,
    });

    collect_workspace_dividers_inner(first, r1, out);
    collect_workspace_dividers_inner(second, r2, out);
}

/// Check if a mouse position is within hit-test tolerance of a workspace divider.
fn is_within_workspace_divider(divider: &WorkspaceDivider, mouse_x: f32, mouse_y: f32) -> bool {
    divider::hits(&divider.rect, mouse_x, mouse_y)
}

// ---------------------------------------------------------------------------
// Workspace directional focus helpers
// ---------------------------------------------------------------------------

fn best_workspace_candidate_in_direction(
    current_rect: Rect,
    current_id: WorkspaceId,
    direction: FocusDirection,
    rects: &[(WorkspaceId, Rect)],
) -> Option<WorkspaceId> {
    let mut best: Option<(WorkspaceId, f32)> = None;
    for &(id, rect) in rects {
        if id == current_id {
            continue;
        }
        let Some(dist) = candidate_distance(current_rect, rect, direction) else {
            continue;
        };
        if best.is_none_or(|(_, best_dist)| dist < best_dist) {
            best = Some((id, dist));
        }
    }
    best.map(|(id, _)| id)
}

fn wrapped_workspace_candidate_in_direction(
    current_rect: Rect,
    current_id: WorkspaceId,
    direction: FocusDirection,
    viewport: Rect,
    rects: &[(WorkspaceId, Rect)],
) -> Option<WorkspaceId> {
    let mut best: Option<(WorkspaceId, f32)> = None;
    for &(id, rect) in rects {
        if id == current_id {
            continue;
        }
        let Some(dist) = wrapped_candidate_distance(current_rect, rect, direction, viewport) else {
            continue;
        };
        if best.is_none_or(|(_, best_dist)| dist < best_dist) {
            best = Some((id, dist));
        }
    }
    best.map(|(id, _)| id)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Single-leaf tree survives a `to_tree` → `from_tree` roundtrip.
    #[test]
    fn roundtrip_single_leaf() {
        let ws_id = WorkspaceId::new();
        let layout = WindowLayout::new(ws_id, None);

        let wire = layout.to_tree();
        let restored = WindowLayout::from_tree(&wire);

        let ids = restored.workspace_ids_in_order();
        assert_eq!(ids, vec![ws_id]);
        assert_eq!(restored.focused_workspace_id(), ws_id);
    }

    /// Two-workspace split preserves direction and workspace order.
    #[test]
    fn roundtrip_two_workspace_split() {
        let ws_a = WorkspaceId::new();
        let mut layout = WindowLayout::new(ws_a, None);

        let ws_b =
            layout.split_workspace(SplitDirection::Horizontal, None).expect("split should succeed");

        let wire = layout.to_tree();
        let restored = WindowLayout::from_tree(&wire);

        let ids = restored.workspace_ids_in_order();
        assert_eq!(ids, vec![ws_a, ws_b]);
    }

    /// Complex three-workspace tree preserves exact topology and ratios.
    ///
    /// Original tree (interactive splits equalize by leaf count):
    /// ```text
    ///     V(1/3)
    ///    /      \
    ///   A      H(0.5)
    ///          /    \
    ///         B      C
    /// ```
    #[test]
    fn roundtrip_three_workspace_tree() {
        let ws_a = WorkspaceId::new();
        let mut layout = WindowLayout::new(ws_a, None);

        // Split A → creates B as second child (Vertical = top/bottom).
        let ws_b = layout
            .split_workspace(SplitDirection::Vertical, None)
            .expect("first split should succeed");

        // Focus is now on B. Split B → creates C (Horizontal = side-by-side).
        let ws_c = layout
            .split_workspace(SplitDirection::Horizontal, None)
            .expect("second split should succeed");

        let wire = layout.to_tree();
        let restored = WindowLayout::from_tree(&wire);

        // Leaf order must match: A (top), B (bottom-left), C (bottom-right).
        let ids = restored.workspace_ids_in_order();
        assert_eq!(ids, vec![ws_a, ws_b, ws_c]);

        // Verify the tree structure via rects. Interactive splits equalize,
        // so A keeps a third of the height while B and C split the rest
        // side-by-side.
        let viewport = Rect { x: 0.0, y: 0.0, width: 1000.0, height: 1000.0 };
        let rects = restored.compute_workspace_rects(viewport);

        // A: full width, top third.
        let a_rect = rects.iter().find(|(id, _)| *id == ws_a).map(|(_, r)| *r).unwrap();
        assert!((a_rect.width - 1000.0).abs() < 1.0);
        assert!((a_rect.height - 1000.0 / 3.0).abs() < 1.0);

        // B: left half of the remaining two thirds.
        let b_rect = rects.iter().find(|(id, _)| *id == ws_b).map(|(_, r)| *r).unwrap();
        assert!((b_rect.width - 500.0).abs() < 1.0);
        assert!((b_rect.height - 2000.0 / 3.0).abs() < 1.0);

        // C: right half of the remaining two thirds.
        let c_rect = rects.iter().find(|(id, _)| *id == ws_c).map(|(_, r)| *r).unwrap();
        assert!((c_rect.width - 500.0).abs() < 1.0);
        assert!((c_rect.height - 2000.0 / 3.0).abs() < 1.0);
        assert!((c_rect.x - 500.0).abs() < 1.0);
    }

    /// Interactive splits auto-balance: two same-direction splits leave every
    /// region with a third of the window, even after a divider drag.
    #[test]
    fn split_workspace_equalizes_ratios() {
        let ws_a = WorkspaceId::new();
        let mut layout = WindowLayout::new(ws_a, None);
        let ws_b = layout
            .split_workspace(SplitDirection::Horizontal, None)
            .expect("first split should succeed");
        assert!(layout.set_workspace_ratio(ws_a, ws_b, 0.8), "drag the divider");
        let ws_c = layout
            .split_workspace(SplitDirection::Horizontal, None)
            .expect("second split should succeed");

        let viewport = Rect { x: 0.0, y: 0.0, width: 900.0, height: 300.0 };
        for id in [ws_a, ws_b, ws_c] {
            assert!(
                (rect_for(&layout, viewport, id).expect("region exists").width - 300.0).abs()
                    < 0.01,
                "each region gets a third"
            );
        }
    }

    /// Closing a region promotes its sibling without changing any outer split.
    #[test]
    fn remove_workspace_preserves_sibling_ratios() {
        let (mut layout, ws_a, ws_b, ws_c, viewport) = three_workspace_split_row();
        assert!(layout.set_workspace_ratio(ws_a, ws_b, 0.7));
        assert!(layout.set_workspace_ratio(ws_b, ws_c, 0.2));

        let a_before = rect_for(&layout, viewport, ws_a).expect("A exists");
        assert!((a_before.width - 630.0).abs() < 0.01);
        assert!((rect_for(&layout, viewport, ws_b).expect("B exists").width - 54.0).abs() < 0.01);
        assert!((rect_for(&layout, viewport, ws_c).expect("C exists").width - 216.0).abs() < 0.01);

        assert!(layout.remove_workspace(ws_c));

        let a_after = rect_for(&layout, viewport, ws_a).expect("A exists");
        let b_after = rect_for(&layout, viewport, ws_b).expect("B exists");
        assert_eq!(a_after, a_before, "A's outer ratio is unchanged");
        assert!((b_after.width - 270.0).abs() < 0.01, "B inherits C's parent extent");
        match layout.to_tree() {
            WorkspaceTreeNode::Split { ratio, .. } => assert_eq!(ratio.to_bits(), 0.7f32.to_bits()),
            WorkspaceTreeNode::Leaf { .. } => panic!("expected outer split"),
        }
    }

    fn three_workspace_split_row() -> (WindowLayout, WorkspaceId, WorkspaceId, WorkspaceId, Rect) {
        let ws_a = WorkspaceId::new();
        let mut layout = WindowLayout::new(ws_a, None);
        let ws_b = layout
            .split_workspace(SplitDirection::Horizontal, None)
            .expect("first split should succeed");
        let ws_c = layout
            .split_workspace(SplitDirection::Horizontal, None)
            .expect("second split should succeed");
        let viewport = Rect { x: 0.0, y: 0.0, width: 900.0, height: 300.0 };
        (layout, ws_a, ws_b, ws_c, viewport)
    }

    fn rect_for(layout: &WindowLayout, viewport: Rect, workspace_id: WorkspaceId) -> Option<Rect> {
        layout
            .compute_workspace_rects(viewport)
            .iter()
            .find(|(id, _)| *id == workspace_id)
            .map(|(_, rect)| *rect)
    }

    /// `to_tree` → `from_tree` preserves a non-default split ratio.
    #[test]
    fn roundtrip_preserves_ratio() {
        let ws_a = WorkspaceId::new();
        let tree = WorkspaceTreeNode::Split {
            direction: LayoutDirection::Vertical,
            ratio: 0.3,
            first: Box::new(WorkspaceTreeNode::Leaf {
                workspace_id: ws_a,
                session_ids: vec![],
                pane_trees: vec![],
                active_tab_index: 0,
            }),
            second: Box::new(WorkspaceTreeNode::Leaf {
                workspace_id: WorkspaceId::new(),
                session_ids: vec![],
                pane_trees: vec![],
                active_tab_index: 0,
            }),
        };

        let layout = WindowLayout::from_tree(&tree);
        let roundtripped = layout.to_tree();

        // Extract ratio from the roundtripped tree.
        match roundtripped {
            WorkspaceTreeNode::Split { ratio, .. } => {
                assert!((ratio - 0.3).abs() < f32::EPSILON);
            }
            WorkspaceTreeNode::Leaf { .. } => panic!("expected Split, got Leaf"),
        }
    }

    // @lat: [[test#Test Harness#GPUI Workspace Drag]]
    #[test]
    fn center_rearrange_preserves_ratios_slot_payload_and_source_focus() {
        let (ws_a, ws_b, ws_c) = (WorkspaceId::new(), WorkspaceId::new(), WorkspaceId::new());
        let tree = WorkspaceTreeNode::Split {
            direction: LayoutDirection::Horizontal,
            ratio: 0.7,
            first: Box::new(WorkspaceTreeNode::Split {
                direction: LayoutDirection::Vertical,
                ratio: 0.2,
                first: Box::new(WorkspaceTreeNode::Leaf {
                    workspace_id: ws_a,
                    session_ids: vec![],
                    pane_trees: vec![],
                    active_tab_index: 0,
                }),
                second: Box::new(WorkspaceTreeNode::Leaf {
                    workspace_id: ws_b,
                    session_ids: vec![],
                    pane_trees: vec![],
                    active_tab_index: 0,
                }),
            }),
            second: Box::new(WorkspaceTreeNode::Leaf {
                workspace_id: ws_c,
                session_ids: vec![],
                pane_trees: vec![],
                active_tab_index: 0,
            }),
        };
        let mut layout = WindowLayout::from_tree(&tree);
        let slot = layout.find_workspace_mut(ws_a).expect("source slot");
        slot.name = Some("source".to_owned());
        slot.accent_color = [0.1, 0.2, 0.3, 1.0];

        assert_eq!(layout.rearrange_workspace(ws_a, ws_c, WorkspaceDropZone::Center), Ok(true));
        assert_eq!(layout.workspace_ids_in_order(), vec![ws_c, ws_b, ws_a]);
        assert_eq!(layout.focused_workspace_id(), ws_a);
        let moved = layout.find_workspace(ws_a).expect("moved source slot");
        assert_eq!(moved.name.as_deref(), Some("source"));
        for (actual, expected) in moved.accent_color.into_iter().zip([0.1_f32, 0.2, 0.3, 1.0]) {
            assert_eq!(actual.to_bits(), expected.to_bits());
        }

        match layout.to_tree() {
            WorkspaceTreeNode::Split { ratio: root_ratio, first: first_node, .. } => {
                assert!((root_ratio - 0.7).abs() < f32::EPSILON);
                match *first_node {
                    WorkspaceTreeNode::Split { ratio: nested_ratio, .. } => {
                        assert!((nested_ratio - 0.2).abs() < f32::EPSILON);
                    }
                    WorkspaceTreeNode::Leaf { .. } => panic!("expected nested split"),
                }
            }
            WorkspaceTreeNode::Leaf { .. } => panic!("expected split"),
        }
    }

    #[test]
    fn edge_rearrange_equalizes_structural_move_and_self_drop_is_unchanged() {
        let (mut layout, ws_a, ws_b, ws_c, _) = three_workspace_row();
        let original = layout.to_tree();
        assert_eq!(layout.rearrange_workspace(ws_a, ws_a, WorkspaceDropZone::Center), Ok(false));
        assert_eq!(layout.to_tree(), original);

        assert_eq!(layout.rearrange_workspace(ws_c, ws_a, WorkspaceDropZone::Left), Ok(true));
        assert_eq!(layout.workspace_ids_in_order(), vec![ws_c, ws_a, ws_b]);
        assert_eq!(layout.focused_workspace_id(), ws_c);
        let viewport = Rect { x: 0.0, y: 0.0, width: 300.0, height: 100.0 };
        for (_, region) in layout.compute_workspace_rects(viewport) {
            assert!((region.width - 100.0).abs() < 1.0, "structural move re-equalizes");
        }
    }

    #[test]
    fn directional_move_uses_focused_workspace_and_inserts_at_far_edge() {
        let ws_a = WorkspaceId::new();
        let mut layout = WindowLayout::new(ws_a, None);
        let ws_b =
            layout.split_workspace(SplitDirection::Horizontal, None).expect("second workspace");
        let viewport = Rect { x: 0.0, y: 0.0, width: 200.0, height: 100.0 };

        layout.set_focused_workspace(ws_b);
        assert_eq!(
            layout.move_focused_workspace_in_direction(FocusDirection::Left, viewport),
            Ok(true)
        );
        assert_eq!(layout.workspace_ids_in_order(), vec![ws_b, ws_a]);
        assert_eq!(layout.focused_workspace_id(), ws_b);
    }

    #[test]
    fn directional_move_does_not_wrap_and_reports_no_neighbor_feedback() {
        let (mut layout, ws_a, _, ws_c, viewport) = three_workspace_row();
        layout.set_focused_workspace(ws_a);
        let before = layout.to_tree();

        assert_eq!(layout.find_workspace_in_direction(FocusDirection::Left, viewport), Some(ws_c));
        assert_eq!(
            layout.find_workspace_in_direction_no_wrap(FocusDirection::Left, viewport),
            None
        );
        assert_eq!(
            layout.move_focused_workspace_in_direction(FocusDirection::Left, viewport),
            Ok(false)
        );
        assert_eq!(layout.to_tree(), before);
        assert_eq!(
            workspace_move_no_neighbor_message(FocusDirection::Left),
            "No workspace to the left"
        );
    }

    #[test]
    fn directional_move_matches_equivalent_workspace_drag() {
        let (mut drag, ws_a, ws_b, _, viewport) = three_workspace_row();
        let mut palette = WindowLayout::from_tree(&drag.to_tree());
        drag.set_focused_workspace(ws_b);
        palette.set_focused_workspace(ws_b);

        assert_eq!(drag.rearrange_workspace(ws_b, ws_a, WorkspaceDropZone::Left), Ok(true));
        assert_eq!(
            palette.move_focused_workspace_in_direction(FocusDirection::Left, viewport),
            Ok(true)
        );
        assert_eq!(palette.to_tree(), drag.to_tree());
    }

    fn three_workspace_row() -> (WindowLayout, WorkspaceId, WorkspaceId, WorkspaceId, Rect) {
        let ws_a = WorkspaceId::new();
        let ws_b = WorkspaceId::new();
        let ws_c = WorkspaceId::new();
        let viewport = Rect { x: 0.0, y: 0.0, width: 150.0, height: 100.0 };
        let tree = WorkspaceTreeNode::Split {
            direction: LayoutDirection::Horizontal,
            ratio: 2.0 / 3.0,
            first: Box::new(WorkspaceTreeNode::Split {
                direction: LayoutDirection::Horizontal,
                ratio: 0.5,
                first: Box::new(WorkspaceTreeNode::Leaf {
                    workspace_id: ws_a,
                    session_ids: vec![],
                    pane_trees: vec![],
                    active_tab_index: 0,
                }),
                second: Box::new(WorkspaceTreeNode::Leaf {
                    workspace_id: ws_b,
                    session_ids: vec![],
                    pane_trees: vec![],
                    active_tab_index: 0,
                }),
            }),
            second: Box::new(WorkspaceTreeNode::Leaf {
                workspace_id: ws_c,
                session_ids: vec![],
                pane_trees: vec![],
                active_tab_index: 0,
            }),
        };
        (WindowLayout::from_tree(&tree), ws_a, ws_b, ws_c, viewport)
    }

    #[test]
    fn workspace_focus_wraps_right_to_leftmost_overlapping_workspace() {
        let (mut layout, ws_a, _, ws_c, viewport) = three_workspace_row();
        layout.set_focused_workspace(ws_c);
        assert_eq!(layout.find_workspace_in_direction(FocusDirection::Right, viewport), Some(ws_a));
    }

    #[test]
    fn workspace_focus_prefers_direct_neighbor_before_wrapping() {
        let (mut layout, _, ws_b, ws_c, viewport) = three_workspace_row();
        layout.set_focused_workspace(ws_b);
        assert_eq!(layout.find_workspace_in_direction(FocusDirection::Right, viewport), Some(ws_c));
    }
}
