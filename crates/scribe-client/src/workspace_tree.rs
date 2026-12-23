//! GPUI entity wrapper around the window-level workspace tree ([`WindowLayout`]).
//!
//! [`WorkspaceTree`] owns the window's [`WindowLayout`]: the region topology
//! (splits and ratios) and each region's slot metadata (name, accent, project
//! root). It holds no tabs. The window's tabs live in `TabSessions` and their
//! panes in per-tab `PaneTree` entities, both owned by `PaneShell`.
//!
//! Every mutation calls `cx.notify()`, which is what repaints a window that
//! read this entity while drawing. Nothing is emitted or sent from here: the
//! `ReportWorkspaceTree` payload is built by `PaneShell::wire_tree`, which
//! takes the topology from [`WorkspaceTree::to_tree`] and fills each region's
//! tabs in from the live strip.

use std::collections::HashMap;

use gpui::Context;
use scribe_common::ids::WorkspaceId;
use scribe_common::protocol::{WorkspaceTreeError, WorkspaceTreeNode};

use crate::layout::{Rect, SplitDirection};
use crate::workspace_drag::WorkspaceDropZone;
use crate::workspace_layout::{WindowLayout, WorkspaceSlot};

/// A GPUI model owning the window's workspace split tree.
pub struct WorkspaceTree {
    layout: WindowLayout,
}

impl WorkspaceTree {
    /// Create a window layout with a single empty workspace.
    pub fn new(workspace_id: WorkspaceId, accent: Option<[f32; 4]>) -> Self {
        Self { layout: WindowLayout::new(workspace_id, accent) }
    }

    /// Rebuild a workspace tree from a serialized [`WorkspaceTreeNode`].
    ///
    /// Only topology and workspace IDs are restored; the leaves' tab payload is
    /// ignored here because the shell keeps tabs and pane trees itself.
    pub fn from_tree(tree: &WorkspaceTreeNode) -> Self {
        Self { layout: WindowLayout::from_tree(tree) }
    }

    /// Borrow the underlying pure window layout.
    pub const fn layout(&self) -> &WindowLayout {
        &self.layout
    }

    /// The currently focused workspace ID.
    pub const fn focused_workspace_id(&self) -> WorkspaceId {
        self.layout.focused_workspace_id()
    }

    /// All workspace IDs in tree order.
    pub fn workspace_ids_in_order(&self) -> Vec<WorkspaceId> {
        self.layout.workspace_ids_in_order()
    }

    /// Look up a workspace slot by ID.
    pub fn find_workspace(&self, id: WorkspaceId) -> Option<&WorkspaceSlot> {
        self.layout.find_workspace(id)
    }

    /// Serialize the region topology.
    ///
    /// The slots of this model carry no tabs, so every leaf comes out with an
    /// empty tab payload; `PaneShell::wire_tree` fills it in.
    pub fn to_tree(&self) -> WorkspaceTreeNode {
        self.layout.to_tree(&HashMap::new())
    }

    /// Set the focused workspace and notify observers.
    pub fn set_focused_workspace(&mut self, id: WorkspaceId, cx: &mut Context<Self>) {
        self.layout.set_focused_workspace(id);
        cx.notify();
    }

    /// Rename an existing workspace region, then notify observers.
    ///
    /// The shell builds its first region before the server has answered with a
    /// `Welcome` / `SessionList`, so the root region starts on a client-minted
    /// ID and adopts the server's real [`WorkspaceId`] here as soon as one is
    /// known. Returns `false` (without notifying) when `old_id` is not present.
    pub fn set_workspace_id(
        &mut self,
        old_id: WorkspaceId,
        new_id: WorkspaceId,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.layout.set_workspace_id(old_id, new_id) {
            return false;
        }
        cx.notify();
        true
    }

    /// Remove a workspace region, promoting its sibling, then notify observers.
    ///
    /// Returns `false` (without notifying) when the region is the last one in
    /// the window — a window always has at least one workspace region.
    pub fn remove_workspace(&mut self, workspace_id: WorkspaceId, cx: &mut Context<Self>) -> bool {
        if !self.layout.remove_workspace(workspace_id) {
            return false;
        }
        cx.notify();
        true
    }

    /// Split the focused workspace, then notify observers.
    ///
    /// Returns the new workspace ID, or `None` when the focused workspace was
    /// not found. Notifies only on success.
    pub fn split_workspace(
        &mut self,
        direction: SplitDirection,
        accent: Option<[f32; 4]>,
        cx: &mut Context<Self>,
    ) -> Option<WorkspaceId> {
        let new_id = self.layout.split_workspace(direction, accent)?;
        cx.notify();
        Some(new_id)
    }

    /// Rearrange one workspace at a target zone, then notify observers once.
    pub fn rearrange_workspace(
        &mut self,
        source_workspace_id: WorkspaceId,
        target_workspace_id: WorkspaceId,
        zone: WorkspaceDropZone,
        cx: &mut Context<Self>,
    ) -> Result<bool, WorkspaceTreeError> {
        if !self.layout.rearrange_workspace(source_workspace_id, target_workspace_id, zone)? {
            return Ok(false);
        }
        cx.notify();
        Ok(true)
    }

    /// Move the focused workspace like a directional workspace-pill drop.
    ///
    /// A window edge has no non-wrapping neighbour, so it returns `Ok(false)`
    /// without notifying.
    pub fn move_focused_workspace_in_direction(
        &mut self,
        direction: crate::layout::FocusDirection,
        viewport: Rect,
        cx: &mut Context<Self>,
    ) -> Result<bool, WorkspaceTreeError> {
        if !self.layout.move_focused_workspace_in_direction(direction, viewport)? {
            return Ok(false);
        }
        cx.notify();
        Ok(true)
    }

    /// Reset every workspace split ratio so regions share the window evenly,
    /// then notify observers.
    pub fn equalize_ratios(&mut self, cx: &mut Context<Self>) {
        self.layout.equalize_all_workspace_ratios();
        cx.notify();
    }

    /// Set the ratio of the split between two workspaces (clamped 0.1..=0.9),
    /// then notify observers.
    pub fn set_workspace_ratio(
        &mut self,
        first_ws: WorkspaceId,
        second_ws: WorkspaceId,
        new_ratio: f32,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.layout.set_workspace_ratio(first_ws, second_ws, new_ratio) {
            return false;
        }
        cx.notify();
        true
    }

    /// Compute the pixel rect for each workspace leaf.
    pub fn compute_workspace_rects(&self, viewport: Rect) -> Vec<(WorkspaceId, Rect)> {
        self.layout.compute_workspace_rects(viewport)
    }

    /// Mutate a workspace slot in place (name, project root, accent), then
    /// notify observers.
    ///
    /// Returns `None` (without notifying) when the workspace was not found.
    pub fn update_slot<R>(
        &mut self,
        workspace_id: WorkspaceId,
        edit: impl FnOnce(&mut WorkspaceSlot) -> R,
        cx: &mut Context<Self>,
    ) -> Option<R> {
        let slot = self.layout.find_workspace_mut(workspace_id)?;
        let result = edit(slot);
        cx.notify();
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gpui::{AppContext as _, Entity, TestAppContext};
    use scribe_common::ids::WorkspaceId;
    use scribe_common::protocol::WorkspaceTreeNode;

    use super::WorkspaceTree;
    use crate::layout::SplitDirection;
    use crate::workspace_drag::WorkspaceDropZone;

    /// Return a leaf node's workspace ID, panicking if the node is a split.
    fn leaf_id(node: &WorkspaceTreeNode) -> WorkspaceId {
        match node {
            WorkspaceTreeNode::Leaf { workspace_id, .. } => *workspace_id,
            WorkspaceTreeNode::Split { .. } => panic!("expected a leaf node"),
        }
    }

    /// Observe a workspace tree and return a live counter that increments once
    /// per notification, which is what repaints a window drawing the tree.
    fn notify_counter(entity: &Entity<WorkspaceTree>, cx: &mut TestAppContext) -> Arc<AtomicUsize> {
        let count = Arc::new(AtomicUsize::new(0));
        let sink = Arc::clone(&count);
        cx.update(|app| {
            app.observe(entity, move |_, _| {
                sink.fetch_add(1, Ordering::SeqCst);
            })
            .detach();
        });
        // Flush the deferred observer activation before any mutation.
        cx.update(|_| {});
        count
    }

    // @lat: [[client#GPUI Client Spike#GPUI Layout Entities#Workspace Tree Model]]
    #[gpui::test]
    fn split_notifies_and_yields_a_two_leaf_tree(cx: &mut TestAppContext) {
        let ws_a = WorkspaceId::new();
        let tree = cx.new(|_| WorkspaceTree::new(ws_a, None));
        let count = notify_counter(&tree, cx);

        let ws_b = tree
            .update(cx, |t, cx| t.split_workspace(SplitDirection::Horizontal, None, cx))
            .unwrap();

        assert_eq!(count.load(Ordering::SeqCst), 1, "split notifies once");
        let (first, second) = match tree.read_with(cx, |t, _| t.to_tree()) {
            WorkspaceTreeNode::Split { first, second, .. } => (first, second),
            WorkspaceTreeNode::Leaf { .. } => panic!("expected a split after split_workspace"),
        };
        assert_eq!(leaf_id(&first), ws_a);
        assert_eq!(leaf_id(&second), ws_b);
    }

    // @lat: [[client#GPUI Client Spike#GPUI Layout Entities#Workspace Tree Model]]
    #[gpui::test]
    fn slot_carries_accent_name_and_project_root(cx: &mut TestAppContext) {
        let ws = WorkspaceId::new();
        let accent = [0.1, 0.2, 0.3, 1.0];
        let tree = cx.new(|_| WorkspaceTree::new(ws, Some(accent)));
        let count = notify_counter(&tree, cx);

        // Accent is carried from construction.
        tree.read_with(cx, |t, _| {
            assert_eq!(t.find_workspace(ws).map(|s| s.accent_color), Some(accent));
        });

        // Name and project root are editable via update_slot, which notifies.
        let root = std::path::PathBuf::from("/home/dev/project");
        tree.update(cx, |t, cx| {
            t.update_slot(
                ws,
                |slot| {
                    slot.name = Some("api".to_owned());
                    slot.project_root = Some(root.clone());
                },
                cx,
            )
        })
        .unwrap();

        tree.read_with(cx, |t, _| {
            let slot = t.find_workspace(ws).unwrap();
            assert_eq!(slot.name.as_deref(), Some("api"));
            assert_eq!(
                slot.project_root.as_deref(),
                Some(std::path::Path::new("/home/dev/project"))
            );
        });
        assert_eq!(count.load(Ordering::SeqCst), 1, "one slot edit, one notification");
    }

    // @lat: [[test#Test Harness#GPUI Workspace Drag]]
    #[gpui::test]
    fn workspace_rearrange_notifies_once_and_focuses_the_source(cx: &mut TestAppContext) {
        let ws_a = WorkspaceId::new();
        let tree = cx.new(|_| WorkspaceTree::new(ws_a, None));
        let count = notify_counter(&tree, cx);
        let ws_b = tree
            .update(cx, |tree, cx| tree.split_workspace(SplitDirection::Horizontal, None, cx))
            .expect("second workspace");
        let before = count.load(Ordering::SeqCst);

        assert_eq!(
            tree.update(cx, |tree, cx| {
                tree.rearrange_workspace(ws_a, ws_b, WorkspaceDropZone::Right, cx)
            }),
            Ok(true)
        );
        assert_eq!(count.load(Ordering::SeqCst), before + 1);
        tree.read_with(cx, |tree, _| {
            assert_eq!(tree.focused_workspace_id(), ws_a);
            assert_eq!(tree.workspace_ids_in_order(), vec![ws_b, ws_a]);
            let (first, second) = match tree.to_tree() {
                WorkspaceTreeNode::Split { first, second, .. } => (first, second),
                WorkspaceTreeNode::Leaf { .. } => panic!("expected a split after rearrange"),
            };
            assert_eq!((leaf_id(&first), leaf_id(&second)), (ws_b, ws_a));
        });
    }

    // @lat: [[client#GPUI Client Spike#GPUI Layout Entities#Workspace Tree Model]]
    #[gpui::test]
    fn directional_move_notifies_only_for_a_focused_workspace_mutation(cx: &mut TestAppContext) {
        let ws_a = WorkspaceId::new();
        let tree = cx.new(|_| WorkspaceTree::new(ws_a, None));
        let count = notify_counter(&tree, cx);
        let ws_b = tree
            .update(cx, |tree, cx| tree.split_workspace(SplitDirection::Horizontal, None, cx))
            .expect("second workspace");
        let before_move = count.load(Ordering::SeqCst);
        let viewport = crate::layout::Rect { x: 0.0, y: 0.0, width: 200.0, height: 100.0 };

        assert_eq!(
            tree.update(cx, |tree, cx| {
                tree.move_focused_workspace_in_direction(
                    crate::layout::FocusDirection::Left,
                    viewport,
                    cx,
                )
            }),
            Ok(true)
        );
        assert_eq!(count.load(Ordering::SeqCst), before_move + 1);
        tree.read_with(cx, |tree, _| {
            assert_eq!(tree.focused_workspace_id(), ws_b);
            assert_eq!(tree.workspace_ids_in_order(), vec![ws_b, ws_a]);
        });

        assert_eq!(
            tree.update(cx, |tree, cx| {
                tree.move_focused_workspace_in_direction(
                    crate::layout::FocusDirection::Left,
                    viewport,
                    cx,
                )
            }),
            Ok(false)
        );
        assert_eq!(count.load(Ordering::SeqCst), before_move + 1);
    }

    #[gpui::test]
    fn set_workspace_ratio_clamps_and_notifies(cx: &mut TestAppContext) {
        let ws_a = WorkspaceId::new();
        let tree = cx.new(|_| WorkspaceTree::new(ws_a, None));
        let count = notify_counter(&tree, cx);

        let ws_b = tree
            .update(cx, |t, cx| t.split_workspace(SplitDirection::Horizontal, None, cx))
            .unwrap();
        // Request a degenerate ratio; expect a clamp to 0.9 in the tree.
        assert!(tree.update(cx, |t, cx| t.set_workspace_ratio(ws_a, ws_b, 3.0, cx)));

        match tree.read_with(cx, |t, _| t.to_tree()) {
            WorkspaceTreeNode::Split { ratio, .. } => {
                assert!((ratio - 0.9).abs() < f32::EPSILON, "ratio clamped to 0.9");
            }
            WorkspaceTreeNode::Leaf { .. } => panic!("expected split"),
        }
        assert_eq!(count.load(Ordering::SeqCst), 2, "split + ratio each notify");
    }
}
