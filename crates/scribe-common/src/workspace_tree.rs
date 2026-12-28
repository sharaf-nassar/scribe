//! The conventions of the wire workspace tree, written once.
//!
//! [`WorkspaceTreeNode`] and [`PaneTreeNode`] are declared in
//! [`crate::protocol`], and their shape is a compatibility surface. A
//! workspace leaf encodes its tabs as three loosely coupled fields, and what
//! makes them meaningful is a set of rules that both sides of the IPC boundary
//! used to restate at every walk:
//!
//! - `pane_trees` runs parallel to `session_ids` and may be shorter. A missing
//!   entry and a `None` entry both mean a single-pane tab.
//! - A single-pane tab is stored as `None`, never as a `Leaf` tree
//!   ([`PaneTreeNode::into_stored`]).
//! - A tab's identity is its `session_ids` entry, not the first leaf of its
//!   pane tree.
//! - `active_tab_index` may be out of range.
//! - Dropping leaves collapses a split with one surviving side into that side
//!   ([`PaneTreeNode::fold`], [`WorkspaceTreeNode::fold`]).
//! - A workspace id can name more than one leaf. [`WorkspaceTreeNode::leaf`]
//!   and [`WorkspaceTreeNode::leaf_mut`] answer with the first, and a question
//!   about any of them walks [`WorkspaceTreeNode::leaves`].
//!
//! Everything here is an inherent method on the existing types or a borrowed
//! view of one leaf. Nothing changes what is serialized.

use crate::ids::{SessionId, WorkspaceId};
use crate::protocol::{
    LayoutDirection, PaneTreeNode, WorkspaceTreeNode, active_tab_index_after_departure,
    workspace_tree_contains,
};

impl PaneTreeNode {
    /// Rebuild the tree bottom-up, keeping the leaves `leaf` answers for.
    ///
    /// This owns the collapse rule: a split whose two sides both survive is
    /// rebuilt through `split`, a split with one surviving side becomes that
    /// side, and a tree with no surviving leaf is `None`. `T` is whatever the
    /// caller is lowering to, which may be this type again
    /// ([`Self::retain_sessions`]) or another tree altogether.
    pub fn fold<T>(
        &self,
        mut leaf: impl FnMut(SessionId) -> Option<T>,
        split: impl Fn(LayoutDirection, f32, T, T) -> T,
    ) -> Option<T> {
        self.fold_with(&mut leaf, &split)
    }

    fn fold_with<T>(
        &self,
        leaf: &mut impl FnMut(SessionId) -> Option<T>,
        split: &impl Fn(LayoutDirection, f32, T, T) -> T,
    ) -> Option<T> {
        match self {
            Self::Leaf { session_id } => leaf(*session_id),
            Self::Split { direction, ratio, first, second } => {
                let first = first.fold_with(leaf, split);
                let second = second.fold_with(leaf, split);
                match (first, second) {
                    (Some(first), Some(second)) => Some(split(*direction, *ratio, first, second)),
                    (only, None) | (None, only) => only,
                }
            }
        }
    }

    /// This tree without the sessions `keep` rejects, or `None` when none is
    /// left. A split with one dead side collapses to the survivor.
    #[must_use]
    pub fn retain_sessions(&self, mut keep: impl FnMut(SessionId) -> bool) -> Option<Self> {
        self.fold(
            |session_id| keep(session_id).then_some(Self::Leaf { session_id }),
            |direction, ratio, first, second| Self::Split {
                direction,
                ratio,
                first: Box::new(first),
                second: Box::new(second),
            },
        )
    }

    /// Every session in the tree, depth-first. A session named by two leaves
    /// is listed twice.
    #[must_use]
    pub fn sessions(&self) -> Vec<SessionId> {
        let mut out = Vec::new();
        self.collect_sessions(&mut out);
        out
    }

    fn collect_sessions(&self, out: &mut Vec<SessionId>) {
        match self {
            Self::Leaf { session_id } => out.push(*session_id),
            Self::Split { first, second, .. } => {
                first.collect_sessions(out);
                second.collect_sessions(out);
            }
        }
    }

    /// Whether any leaf is `session_id`.
    #[must_use]
    pub fn contains(&self, session_id: SessionId) -> bool {
        match self {
            Self::Leaf { session_id: leaf } => *leaf == session_id,
            Self::Split { first, second, .. } => {
                first.contains(session_id) || second.contains(session_id)
            }
        }
    }

    /// The session of the first leaf, depth-first.
    ///
    /// This is not a tab's identity: that is its `session_ids` entry. It is
    /// what stands in for the tab once that session is gone.
    #[must_use]
    pub fn first_session(&self) -> SessionId {
        match self {
            Self::Leaf { session_id } => *session_id,
            Self::Split { first, .. } => first.first_session(),
        }
    }

    /// This tree as a workspace leaf stores it for one tab: a split as
    /// itself, a single pane as `None`.
    #[must_use]
    pub fn into_stored(self) -> Option<Self> {
        matches!(self, Self::Split { .. }).then_some(self)
    }
}

/// One tab of a workspace leaf: its session and the pane split stored for it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WireTab<'a> {
    /// The tab's identity: its `session_ids` entry.
    pub session_id: SessionId,
    /// The split stored for the tab, or `None` for a single-pane tab.
    pub pane_tree: Option<&'a PaneTreeNode>,
}

impl<'a> WireTab<'a> {
    /// The tab at `index` of a leaf's parallel arrays, or `None` past the end
    /// of `session_ids`. `pane_trees` may be shorter: a tab it does not reach
    /// is a single-pane tab.
    #[must_use]
    pub fn at(
        session_ids: &[SessionId],
        pane_trees: &'a [Option<PaneTreeNode>],
        index: usize,
    ) -> Option<Self> {
        let session_id = *session_ids.get(index)?;
        Some(Self { session_id, pane_tree: pane_trees.get(index).and_then(Option::as_ref) })
    }

    /// The split this tab displays: its stored tree, or a single-pane leaf of
    /// its own session.
    #[must_use]
    pub fn display_tree(&self) -> PaneTreeNode {
        self.pane_tree.cloned().unwrap_or(PaneTreeNode::Leaf { session_id: self.session_id })
    }

    /// Whether `session_id` is this tab or one of its panes.
    #[must_use]
    pub fn holds(&self, session_id: SessionId) -> bool {
        self.session_id == session_id
            || self.pane_tree.is_some_and(|panes| panes.contains(session_id))
    }
}

/// A borrowed view of one workspace leaf.
#[derive(Debug, Clone, Copy)]
pub struct WorkspaceLeaf<'a> {
    workspace_id: WorkspaceId,
    session_ids: &'a [SessionId],
    pane_trees: &'a [Option<PaneTreeNode>],
    active_tab_index: usize,
}

impl<'a> WorkspaceLeaf<'a> {
    /// The workspace this leaf names.
    #[must_use]
    pub const fn workspace_id(&self) -> WorkspaceId {
        self.workspace_id
    }

    /// The leaf's tabs, in order, by session.
    #[must_use]
    pub const fn session_ids(&self) -> &'a [SessionId] {
        self.session_ids
    }

    /// `active_tab_index` exactly as reported. It may be out of range; see
    /// [`Self::active_tab`] for the clamped reading.
    #[must_use]
    pub const fn reported_active_index(&self) -> usize {
        self.active_tab_index
    }

    /// The leaf's tabs, in order, each with the split stored for it.
    pub fn tabs(&self) -> impl Iterator<Item = WireTab<'a>> + use<'a> {
        let (session_ids, pane_trees) = (self.session_ids, self.pane_trees);
        (0..session_ids.len()).filter_map(move |index| WireTab::at(session_ids, pane_trees, index))
    }

    /// The tab the leaf shows: the reported index, clamped to the last tab.
    /// `None` only for a leaf with no tabs.
    ///
    /// This is the reading for a leaf taken as it is. A caller that drops
    /// tabs first has to remap the reported index over what survives, which
    /// this cannot do for it.
    #[must_use]
    pub fn active_tab(&self) -> Option<SessionId> {
        let index = self.active_tab_index.min(self.session_ids.len().saturating_sub(1));
        self.session_ids.get(index).copied()
    }

    /// The tab that is, or holds as a pane, `session_id`.
    #[must_use]
    pub fn tab_holding(&self, session_id: SessionId) -> Option<SessionId> {
        self.tabs().find(|tab| tab.holds(session_id)).map(|tab| tab.session_id)
    }
}

/// A tab removed from a leaf by [`WorkspaceLeafMut::take_tab`].
#[derive(Debug, Clone, PartialEq)]
pub struct TakenTab {
    /// The tab's identity.
    pub session_id: SessionId,
    /// The split stored for the tab, as it was stored.
    pub pane_tree: Option<PaneTreeNode>,
    /// Every session that moves with the tab, each once: its panes in tree
    /// order, with the tab's own session put first when its tree does not
    /// name it (a single-pane tab, or a split whose root session is gone).
    pub sessions: Vec<SessionId>,
}

/// A mutable view of one workspace leaf's tabs.
///
/// Edits keep the three fields in step: `pane_trees` is padded to
/// `session_ids` before a tab is taken or inserted, so the same index means
/// the same tab in both, and the active index is maintained.
#[derive(Debug)]
pub struct WorkspaceLeafMut<'a> {
    session_ids: &'a mut Vec<SessionId>,
    pane_trees: &'a mut Vec<Option<PaneTreeNode>>,
    active_tab_index: &'a mut usize,
}

impl WorkspaceLeafMut<'_> {
    /// How many tabs the leaf has.
    #[must_use]
    pub fn tab_count(&self) -> usize {
        self.session_ids.len()
    }

    /// Remove the tab `tab_session_id` with its stored split.
    ///
    /// The active index follows [`active_tab_index_after_departure`]. `None`,
    /// with the leaf untouched, when the leaf has no such tab.
    pub fn take_tab(&mut self, tab_session_id: SessionId) -> Option<TakenTab> {
        let index = self.session_ids.iter().position(|session_id| *session_id == tab_session_id)?;
        self.pane_trees.resize(self.session_ids.len(), None);
        let previously_active_index = *self.active_tab_index;
        self.session_ids.remove(index);
        let pane_tree = self.pane_trees.remove(index);
        *self.active_tab_index = active_tab_index_after_departure(
            self.session_ids.len(),
            index,
            previously_active_index,
        );
        let mut sessions = Vec::new();
        for session_id in pane_tree.iter().flat_map(PaneTreeNode::sessions) {
            if !sessions.contains(&session_id) {
                sessions.push(session_id);
            }
        }
        if !sessions.contains(&tab_session_id) {
            sessions.insert(0, tab_session_id);
        }
        Some(TakenTab { session_id: tab_session_id, pane_tree, sessions })
    }

    /// Insert a tab at `index` and make it the leaf's active tab.
    ///
    /// `pane_tree` is stored as given, so pass it in stored form
    /// ([`PaneTreeNode::into_stored`]). Returns `false`, with the leaf
    /// untouched, when `index` is past the end.
    pub fn insert_tab(
        &mut self,
        index: usize,
        tab_session_id: SessionId,
        pane_tree: Option<PaneTreeNode>,
    ) -> bool {
        if index > self.session_ids.len() {
            return false;
        }
        self.pane_trees.resize(self.session_ids.len(), None);
        self.session_ids.insert(index, tab_session_id);
        self.pane_trees.insert(index, pane_tree);
        *self.active_tab_index = index;
        true
    }
}

impl WorkspaceTreeNode {
    /// A leaf for `workspace_id` holding `tabs` in order.
    ///
    /// Each tab's tree is put in stored form, so a single-pane tab given as a
    /// `Leaf` tree is stored as `None` like any other.
    #[must_use]
    pub fn leaf_of(
        workspace_id: WorkspaceId,
        tabs: impl IntoIterator<Item = (SessionId, Option<PaneTreeNode>)>,
        active_tab_index: usize,
    ) -> Self {
        let (session_ids, pane_trees) = tabs
            .into_iter()
            .map(|(session_id, tree)| (session_id, tree.and_then(PaneTreeNode::into_stored)))
            .unzip();
        Self::Leaf { workspace_id, session_ids, pane_trees, active_tab_index }
    }

    /// This node as a leaf view, or `None` for a split.
    #[must_use]
    pub fn as_leaf(&self) -> Option<WorkspaceLeaf<'_>> {
        match self {
            Self::Leaf { workspace_id, session_ids, pane_trees, active_tab_index } => {
                Some(WorkspaceLeaf {
                    workspace_id: *workspace_id,
                    session_ids,
                    pane_trees,
                    active_tab_index: *active_tab_index,
                })
            }
            Self::Split { .. } => None,
        }
    }

    /// Every leaf, left to right. A workspace id that names several leaves
    /// appears once per leaf, which is what an any-match question needs.
    #[must_use]
    pub fn leaves(&self) -> Vec<WorkspaceLeaf<'_>> {
        let mut out = Vec::new();
        self.collect_leaves(&mut out);
        out
    }

    fn collect_leaves<'a>(&'a self, out: &mut Vec<WorkspaceLeaf<'a>>) {
        match self {
            Self::Leaf { .. } => out.extend(self.as_leaf()),
            Self::Split { first, second, .. } => {
                first.collect_leaves(out);
                second.collect_leaves(out);
            }
        }
    }

    /// The first leaf, left to right, that names `workspace_id`.
    ///
    /// First-match: a later leaf with the same id is not consulted. Use
    /// [`Self::leaves`] to ask about all of them.
    #[must_use]
    pub fn leaf(&self, workspace_id: WorkspaceId) -> Option<WorkspaceLeaf<'_>> {
        match self {
            Self::Leaf { .. } => self.as_leaf().filter(|leaf| leaf.workspace_id == workspace_id),
            Self::Split { first, second, .. } => {
                first.leaf(workspace_id).or_else(|| second.leaf(workspace_id))
            }
        }
    }

    /// The tabs of the first leaf, left to right, that names `workspace_id`,
    /// for editing. First-match, like [`Self::leaf`].
    pub fn leaf_mut(&mut self, workspace_id: WorkspaceId) -> Option<WorkspaceLeafMut<'_>> {
        match self {
            Self::Leaf { workspace_id: id, session_ids, pane_trees, active_tab_index } => {
                if *id == workspace_id {
                    Some(WorkspaceLeafMut { session_ids, pane_trees, active_tab_index })
                } else {
                    None
                }
            }
            Self::Split { first, second, .. } => {
                if workspace_tree_contains(first, workspace_id) {
                    first.leaf_mut(workspace_id)
                } else {
                    second.leaf_mut(workspace_id)
                }
            }
        }
    }

    /// Every tab of every leaf, left to right and, within a leaf, in tab
    /// order. Pane sessions are not tabs and are not listed.
    #[must_use]
    pub fn tab_sessions(&self) -> Vec<SessionId> {
        self.leaves().iter().flat_map(|leaf| leaf.session_ids.iter().copied()).collect()
    }

    /// The tab that is, or holds as a pane, `session_id`: the first such tab
    /// of the first leaf that has one.
    #[must_use]
    pub fn tab_holding(&self, session_id: SessionId) -> Option<SessionId> {
        self.leaves().iter().find_map(|leaf| leaf.tab_holding(session_id))
    }

    /// Rebuild the tree bottom-up, keeping the leaves `leaf` answers for.
    ///
    /// The workspace-level twin of [`PaneTreeNode::fold`], with the same
    /// collapse rule: a split with one surviving side becomes that side, and
    /// a tree with no surviving leaf is `None`.
    pub fn fold<T>(
        &self,
        mut leaf: impl FnMut(WorkspaceLeaf<'_>) -> Option<T>,
        split: impl Fn(LayoutDirection, f32, T, T) -> T,
    ) -> Option<T> {
        self.fold_with(&mut leaf, &split)
    }

    fn fold_with<T>(
        &self,
        leaf: &mut impl FnMut(WorkspaceLeaf<'_>) -> Option<T>,
        split: &impl Fn(LayoutDirection, f32, T, T) -> T,
    ) -> Option<T> {
        match self {
            Self::Leaf { .. } => self.as_leaf().and_then(leaf),
            Self::Split { direction, ratio, first, second } => {
                let first = first.fold_with(leaf, split);
                let second = second.fold_with(leaf, split);
                match (first, second) {
                    (Some(first), Some(second)) => Some(split(*direction, *ratio, first, second)),
                    (only, None) | (None, only) => only,
                }
            }
        }
    }

    /// This tree with each leaf replaced by what `leaf` answers, or dropped
    /// when it answers `None`; `None` when no leaf is left.
    #[must_use]
    pub fn filter_map_leaves(
        &self,
        leaf: impl FnMut(WorkspaceLeaf<'_>) -> Option<Self>,
    ) -> Option<Self> {
        self.fold(leaf, |direction, ratio, first, second| Self::Split {
            direction,
            ratio,
            first: Box::new(first),
            second: Box::new(second),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(session_id: SessionId) -> PaneTreeNode {
        PaneTreeNode::Leaf { session_id }
    }

    fn pane_split(first: PaneTreeNode, second: PaneTreeNode) -> PaneTreeNode {
        PaneTreeNode::Split {
            direction: LayoutDirection::Horizontal,
            ratio: 0.25,
            first: Box::new(first),
            second: Box::new(second),
        }
    }

    fn region_split(first: WorkspaceTreeNode, second: WorkspaceTreeNode) -> WorkspaceTreeNode {
        WorkspaceTreeNode::Split {
            direction: LayoutDirection::Vertical,
            ratio: 0.75,
            first: Box::new(first),
            second: Box::new(second),
        }
    }

    fn leaf(
        workspace_id: WorkspaceId,
        session_ids: Vec<SessionId>,
        pane_trees: Vec<Option<PaneTreeNode>>,
        active_tab_index: usize,
    ) -> WorkspaceTreeNode {
        WorkspaceTreeNode::Leaf { workspace_id, session_ids, pane_trees, active_tab_index }
    }

    #[test]
    fn dropping_one_side_of_a_pane_split_collapses_it_to_the_survivor() {
        let (a, b, c) = (SessionId::new(), SessionId::new(), SessionId::new());
        let tree = pane_split(pane_split(pane(a), pane(b)), pane(c));

        assert_eq!(tree.retain_sessions(|_| true), Some(tree.clone()));
        // The inner split loses `a` and becomes `b`; the outer split survives
        // with its own direction and ratio.
        assert_eq!(tree.retain_sessions(|id| id != a), Some(pane_split(pane(b), pane(c))));
        // The outer split loses `c` and becomes the inner split.
        assert_eq!(tree.retain_sessions(|id| id != c), Some(pane_split(pane(a), pane(b))));
        assert_eq!(tree.retain_sessions(|id| id == b), Some(pane(b)));
        assert_eq!(tree.retain_sessions(|_| false), None);
    }

    #[test]
    fn a_pane_tree_answers_for_its_sessions_in_depth_first_order() {
        let (a, b, c) = (SessionId::new(), SessionId::new(), SessionId::new());
        let tree = pane_split(pane_split(pane(a), pane(b)), pane_split(pane(c), pane(a)));

        assert_eq!(tree.sessions(), vec![a, b, c, a], "a repeated session is listed twice");
        assert_eq!(tree.first_session(), a);
        assert!(tree.contains(c));
        assert!(!tree.contains(SessionId::new()));
    }

    #[test]
    fn a_single_pane_tab_is_stored_as_none() {
        let (a, b) = (SessionId::new(), SessionId::new());
        assert_eq!(pane(a).into_stored(), None);
        let split = pane_split(pane(a), pane(b));
        assert_eq!(split.clone().into_stored(), Some(split.clone()));

        let workspace = WorkspaceId::new();
        let built = WorkspaceTreeNode::leaf_of(
            workspace,
            [(a, Some(pane(a))), (b, None), (a, Some(split.clone()))],
            2,
        );
        assert_eq!(built, leaf(workspace, vec![a, b, a], vec![None, None, Some(split)], 2));
    }

    #[test]
    fn tabs_past_the_end_of_a_short_pane_tree_list_are_single_pane() {
        let (a, b, c, inner) =
            (SessionId::new(), SessionId::new(), SessionId::new(), SessionId::new());
        let split = pane_split(pane(a), pane(inner));
        // `pane_trees` stops after the first tab; an empty list is the
        // older-peer form of "every tab is single-pane".
        let node = leaf(WorkspaceId::new(), vec![a, b, c], vec![Some(split.clone())], 0);
        let view = node.as_leaf().unwrap();
        let tabs: Vec<_> = view.tabs().collect();

        assert_eq!(tabs.len(), 3);
        assert_eq!(tabs[0], WireTab { session_id: a, pane_tree: Some(&split) });
        assert_eq!(tabs[1], WireTab { session_id: b, pane_tree: None });
        assert_eq!(tabs[2], WireTab { session_id: c, pane_tree: None });
        assert_eq!(tabs[0].display_tree(), split);
        assert_eq!(tabs[2].display_tree(), pane(c), "a single-pane tab displays its own session");
        assert!(WireTab::at(view.session_ids(), &[], 3).is_none(), "no tab past `session_ids`");
        // A tab is found by its own session or by a pane inside its split.
        assert_eq!(view.tab_holding(inner), Some(a));
        assert_eq!(view.tab_holding(c), Some(c));
        assert_eq!(view.tab_holding(SessionId::new()), None);
    }

    #[test]
    fn an_out_of_range_active_index_reads_as_the_last_tab() {
        let (a, b) = (SessionId::new(), SessionId::new());
        let workspace = WorkspaceId::new();
        let read =
            |active| leaf(workspace, vec![a, b], vec![], active).as_leaf().unwrap().active_tab();

        assert_eq!(read(0), Some(a));
        assert_eq!(read(1), Some(b));
        assert_eq!(read(7), Some(b));
        let empty = leaf(workspace, vec![], vec![], 3);
        let view = empty.as_leaf().unwrap();
        assert_eq!(view.active_tab(), None);
        assert_eq!(view.reported_active_index(), 3, "the reported index is not rewritten");
    }

    #[test]
    fn a_duplicated_workspace_id_is_first_match_by_leaf_and_any_match_by_leaves() {
        let workspace = WorkspaceId::new();
        let other = WorkspaceId::new();
        let (a, b) = (SessionId::new(), SessionId::new());
        let mut tree = region_split(
            leaf(workspace, vec![a], vec![], 0),
            region_split(leaf(other, vec![b], vec![], 0), leaf(workspace, vec![], vec![], 0)),
        );

        // `leaf` stops at the first leaf, which has a tab.
        assert_eq!(tree.leaf(workspace).unwrap().session_ids(), [a]);
        // The later, empty duplicate is only seen by walking every leaf.
        let empty_somewhere = tree
            .leaves()
            .iter()
            .any(|leaf| leaf.workspace_id() == workspace && leaf.session_ids().is_empty());
        assert!(empty_somewhere);
        assert_eq!(tree.leaves().len(), 3);
        assert!(tree.leaf(WorkspaceId::new()).is_none());

        // `leaf_mut` edits the same first leaf `leaf` reads.
        assert!(tree.leaf_mut(workspace).unwrap().take_tab(a).is_some());
        assert!(tree.leaf(workspace).unwrap().session_ids().is_empty());
        assert!(tree.leaf_mut(WorkspaceId::new()).is_none());
        assert_eq!(tree.tab_sessions(), vec![b]);
    }

    #[test]
    fn taking_a_tab_pads_the_tree_list_and_moves_the_active_index() {
        let workspace = WorkspaceId::new();
        let (a, b, c, pane_of_b) =
            (SessionId::new(), SessionId::new(), SessionId::new(), SessionId::new());
        let split = pane_split(pane(pane_of_b), pane(pane_of_b));
        // `pane_trees` is shorter than `session_ids`, and the split stored for
        // `b` does not name `b` itself.
        let mut tree = leaf(workspace, vec![a, b, c], vec![None, Some(split.clone())], 2);

        let taken = tree.leaf_mut(workspace).unwrap().take_tab(b).unwrap();
        assert_eq!(taken.session_id, b);
        assert_eq!(taken.pane_tree, Some(split));
        assert_eq!(
            taken.sessions,
            vec![b, pane_of_b],
            "the tab leads, and each pane is named once"
        );
        // `c` was active at index 2 and is still the active tab at index 1.
        assert_eq!(tree, leaf(workspace, vec![a, c], vec![None, None], 1));

        // A single-pane tab moves as just its own session.
        let lone = tree.leaf_mut(workspace).unwrap().take_tab(a).unwrap();
        assert_eq!((lone.pane_tree, lone.sessions), (None, vec![a]));
        // A tab the leaf does not have leaves it untouched.
        let before = tree.clone();
        assert!(tree.leaf_mut(workspace).unwrap().take_tab(b).is_none());
        assert_eq!(tree, before);
    }

    #[test]
    fn inserting_a_tab_keeps_the_lists_parallel_and_activates_it() {
        let workspace = WorkspaceId::new();
        let (a, b, moved, moved_pane) =
            (SessionId::new(), SessionId::new(), SessionId::new(), SessionId::new());
        let split = pane_split(pane(moved), pane(moved_pane));
        let mut tree = leaf(workspace, vec![a, b], vec![], 0);
        let mut tabs = tree.leaf_mut(workspace).unwrap();

        assert_eq!(tabs.tab_count(), 2);
        assert!(!tabs.insert_tab(3, moved, None), "past the end is refused");
        assert!(tabs.insert_tab(1, moved, Some(split.clone())));
        assert_eq!(tree, leaf(workspace, vec![a, moved, b], vec![None, Some(split), None], 1));
        assert_eq!(tree.tab_holding(moved_pane), Some(moved));
        assert_eq!(tree.tab_sessions(), vec![a, moved, b], "a pane is not a tab");
    }

    #[test]
    fn dropping_a_workspace_leaf_collapses_its_split_to_the_survivor() {
        let (left, middle, right) = (WorkspaceId::new(), WorkspaceId::new(), WorkspaceId::new());
        let session = SessionId::new();
        let node = |workspace| leaf(workspace, vec![session], vec![], 0);
        let tree = region_split(region_split(node(left), node(middle)), node(right));
        let without = |dropped: WorkspaceId| {
            tree.filter_map_leaves(|leaf| {
                (leaf.workspace_id() != dropped).then(|| node(leaf.workspace_id()))
            })
        };

        assert_eq!(without(WorkspaceId::new()), Some(tree.clone()));
        assert_eq!(without(left), Some(region_split(node(middle), node(right))));
        assert_eq!(without(right), Some(region_split(node(left), node(middle))));
        assert_eq!(tree.filter_map_leaves(|_| None), None);
        // `fold` lowers to another type with the same collapse rule.
        let names = tree.fold(
            |leaf| (leaf.workspace_id() != middle).then(|| vec![leaf.workspace_id()]),
            |_, _, mut first, second| {
                first.extend(second);
                first
            },
        );
        assert_eq!(names, Some(vec![left, right]));
    }
}
