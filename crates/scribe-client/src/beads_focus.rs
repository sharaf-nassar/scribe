//! Keyboard-focus wiring a window keeps for its Beads boards across frames.
//!
//! GPUI registers a Tab stop only for a mounted handle and drops it when the
//! handle goes away, so a board control that got a fresh `FocusHandle` on
//! every render would reset Tab order and lose focus on every repaint. This
//! module owns those handles instead: one [`WorkspaceFocus`] per visible
//! board, built and pruned by a single [`BoardFocus::sync`].
//!
//! The same pass is where keyboard focus reaches the board store. GPUI divs
//! carry no focus-in/focus-out element callback -- only
//! `Window::on_focus_in`/`on_focus_out` subscriptions, which need a
//! `&mut Window` no free-function board renderer has -- so `sync` reads
//! `is_focused(window)` once per frame and folds it into the same hover state
//! the pointer already drives.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use gpui::{App, FocusHandle, Window};
use scribe_common::ids::WorkspaceId;
use scribe_common::protocol::BeadsIssueQueue;

use crate::beads_board::{BeadsBoards, FlowHoverSource, LaneHoverSource};
use crate::beads_flow::{FlowBandControl, FlowNodeControl};
use crate::beads_panel::BeadsPanels;

/// Every visible board's focus handles, keyed by workspace.
///
/// A workspace has an entry exactly while its board is visible, and the Flow
/// half of that entry exactly while the board is in Flow. Both are decided in
/// [`Self::sync`], so there is one liveness rule to keep rather than one per
/// kind of handle.
#[derive(Default)]
pub struct BoardFocus {
    workspaces: HashMap<WorkspaceId, WorkspaceFocus>,
}

/// One visible board's stable Tab stops.
struct WorkspaceFocus {
    /// Blocked's and Done's collapsed-lane control. One handle per queue
    /// serves that queue's tab, its hover/focus-open drawer, and the pinned
    /// lane's own unpin control across all three paint states.
    blocked_tab: FocusHandle,
    done_tab: FocusHandle,
    /// Every Backlog/Ready/In-progress row by issue id: the rows a keyboard
    /// move can grab (A2-I6).
    rows: HashMap<String, FocusHandle>,
    /// Present only while the board paints Flow, so leaving Flow drops these
    /// handles and re-entering starts from fresh ones.
    flow: Option<FlowFocus>,
}

/// The Flow strip's stable Tab stops and the focus it last reported.
struct FlowFocus {
    /// The band's `← LANES` and `LANES` exit controls.
    back: FocusHandle,
    lanes: FocusHandle,
    /// Focus and activation for every node of the frozen graph.
    nodes: HashMap<String, FlowNodeControl>,
    /// The node that held keyboard focus as of the last frame, so a node
    /// that is still focused can be told from one newly focused (A3-I6).
    focused_node: Option<String>,
}

/// What [`BoardFocus::sync`] reads each frame.
#[derive(Clone, Copy)]
pub struct BoardFocusSync<'a> {
    /// Every board painting this frame, each with whether it is pinned.
    pub visible: &'a [(WorkspaceId, bool)],
    pub boards: &'a Arc<Mutex<BeadsBoards>>,
    pub panels: &'a Arc<Mutex<BeadsPanels>>,
}

/// What one visible board needs handles for this frame.
struct BoardNeeds {
    workspace_id: WorkspaceId,
    rows: HashSet<String>,
    /// The frozen graph's node ids, or `None` while the board paints lanes.
    flow_nodes: Option<Vec<String>>,
}

impl BoardFocus {
    /// Bring the handles in line with the boards visible this frame, then
    /// fold the window's keyboard focus into the board store.
    ///
    /// Returns each Flow node that gained keyboard focus since the last
    /// frame, for the caller to scroll into view. Only the rising edge is
    /// reported: a node that already had focus must not fight a wheel scroll
    /// the reader took since (A3-I6).
    ///
    /// The store is visited twice and never held while a handle is built,
    /// because creating one allocates inside GPUI.
    pub fn sync(
        &mut self,
        input: BoardFocusSync<'_>,
        window: &Window,
        cx: &App,
    ) -> Vec<(WorkspaceId, String)> {
        let Some(needs) = board_needs(input) else { return Vec::new() };
        self.workspaces
            .retain(|workspace_id, _| needs.iter().any(|need| need.workspace_id == *workspace_id));
        for need in needs {
            let focus =
                self.workspaces.entry(need.workspace_id).or_insert_with(|| WorkspaceFocus::new(cx));
            focus.sync_rows(&need.rows, cx);
            focus.sync_flow(need.workspace_id, need.flow_nodes, input, cx);
        }
        let Ok(mut boards) = input.boards.lock() else { return Vec::new() };
        let mut newly_focused = Vec::new();
        for (workspace_id, focus) in &mut self.workspaces {
            focus.report_lane_focus(*workspace_id, window, &mut boards);
            let Some(flow) = focus.flow.as_mut() else { continue };
            if let Some(issue_id) = flow.report_node_focus(*workspace_id, window, &mut boards) {
                newly_focused.push((*workspace_id, issue_id));
            }
        }
        newly_focused
    }

    /// `workspace_id`'s Blocked and Done collapsed-lane handles, in that
    /// order. `None` for a board [`Self::sync`] has not seen as visible.
    #[must_use]
    pub fn lane_tabs(&self, workspace_id: WorkspaceId) -> Option<(FocusHandle, FocusHandle)> {
        let focus = self.workspaces.get(&workspace_id)?;
        Some((focus.blocked_tab.clone(), focus.done_tab.clone()))
    }

    /// `workspace_id`'s row handles by issue id.
    #[must_use]
    pub fn rows(&self, workspace_id: WorkspaceId) -> HashMap<String, FocusHandle> {
        self.workspaces.get(&workspace_id).map(|focus| focus.rows.clone()).unwrap_or_default()
    }

    /// `workspace_id`'s Flow node controls by issue id; empty while the
    /// board paints lanes.
    #[must_use]
    pub fn flow_nodes(&self, workspace_id: WorkspaceId) -> HashMap<String, FlowNodeControl> {
        self.flow(workspace_id).map(|flow| flow.nodes.clone()).unwrap_or_default()
    }

    /// The Flow band's exit-control focus and callback for `workspace_id`.
    ///
    /// Stable cached handles while this strip is actually in Flow; a
    /// lanes-mode board still needs a value (one `BeadsBoardRender` shape
    /// serves both modes) but never mounts it, so a fresh throwaway pair
    /// costs nothing.
    #[must_use]
    pub fn flow_band(
        &self,
        workspace_id: WorkspaceId,
        boards: &Arc<Mutex<BeadsBoards>>,
        cx: &App,
    ) -> FlowBandControl {
        let (back_focus, lanes_focus) = self.flow(workspace_id).map_or_else(
            || (cx.focus_handle(), cx.focus_handle()),
            |flow| (flow.back.clone(), flow.lanes.clone()),
        );
        flow_band_control(back_focus, lanes_focus, workspace_id, Arc::clone(boards))
    }

    /// Whether any Flow node in any visible board holds keyboard focus.
    #[must_use]
    pub fn flow_node_has_focus(&self, window: &Window) -> bool {
        self.workspaces
            .values()
            .filter_map(|focus| focus.flow.as_ref())
            .any(|flow| flow.nodes.values().any(|control| control.focus.is_focused(window)))
    }

    fn flow(&self, workspace_id: WorkspaceId) -> Option<&FlowFocus> {
        self.workspaces.get(&workspace_id)?.flow.as_ref()
    }
}

/// Read, in one visit to the board store, what every visible board needs
/// handles for. `None` only when the store's lock is poisoned.
fn board_needs(input: BoardFocusSync<'_>) -> Option<Vec<BoardNeeds>> {
    let boards = input.boards.lock().ok()?;
    Some(
        input
            .visible
            .iter()
            .map(|(workspace_id, _)| BoardNeeds {
                workspace_id: *workspace_id,
                rows: boards.eligible_row_ids(*workspace_id),
                flow_nodes: boards
                    .flow(*workspace_id)
                    .map(|flow| flow.graph.nodes.iter().map(|node| node.id.clone()).collect()),
            })
            .collect(),
    )
}

impl WorkspaceFocus {
    fn new(cx: &App) -> Self {
        Self {
            blocked_tab: cx.focus_handle().tab_stop(true),
            done_tab: cx.focus_handle().tab_stop(true),
            rows: HashMap::new(),
            flow: None,
        }
    }

    /// Keep one handle per eligible row and drop the ones a card no longer
    /// holds.
    fn sync_rows(&mut self, ids: &HashSet<String>, cx: &App) {
        self.rows.retain(|issue_id, _| ids.contains(issue_id));
        for issue_id in ids {
            self.rows.entry(issue_id.clone()).or_insert_with(|| cx.focus_handle().tab_stop(true));
        }
    }

    /// Keep the Flow handles while the board is in Flow and drop them all
    /// when it is not.
    fn sync_flow(
        &mut self,
        workspace_id: WorkspaceId,
        node_ids: Option<Vec<String>>,
        input: BoardFocusSync<'_>,
        cx: &App,
    ) {
        let Some(node_ids) = node_ids else {
            self.flow = None;
            return;
        };
        let flow = self.flow.get_or_insert_with(|| FlowFocus {
            back: cx.focus_handle().tab_stop(true),
            lanes: cx.focus_handle().tab_stop(true),
            nodes: HashMap::new(),
            focused_node: None,
        });
        flow.nodes.retain(|issue_id, _| node_ids.contains(issue_id));
        for issue_id in node_ids {
            flow.nodes.entry(issue_id).or_insert_with(|| {
                flow_node_control(
                    cx.focus_handle(),
                    workspace_id,
                    Arc::clone(input.boards),
                    Arc::clone(input.panels),
                )
            });
        }
    }

    /// Reconcile keyboard focus on the collapsed-lane controls into
    /// `hover_lane`'s `Focus` source, A2-I1's keyboard equivalent to hovering
    /// the tab. `hover_lane` is a no-op once nothing has changed, so calling
    /// it every frame costs nothing once focus settles.
    fn report_lane_focus(
        &self,
        workspace_id: WorkspaceId,
        window: &Window,
        boards: &mut BeadsBoards,
    ) {
        for (queue, handle) in
            [(BeadsIssueQueue::Blocked, &self.blocked_tab), (BeadsIssueQueue::Done, &self.done_tab)]
        {
            boards.hover_lane(
                workspace_id,
                queue,
                LaneHoverSource::Focus,
                handle.is_focused(window),
            );
        }
    }
}

impl FlowFocus {
    /// Feed every node's live keyboard focus into the shared hover trace
    /// (A3-I3: "hover and keyboard focus apply the same path trace"), and
    /// return the focused node if it was not the focused one last frame.
    fn report_node_focus(
        &mut self,
        workspace_id: WorkspaceId,
        window: &Window,
        boards: &mut BeadsBoards,
    ) -> Option<String> {
        let mut focused = None;
        for (issue_id, control) in &self.nodes {
            let is_focused = control.focus.is_focused(window);
            boards.set_flow_hover(workspace_id, issue_id, FlowHoverSource::Focus, is_focused);
            if is_focused {
                focused = Some(issue_id.clone());
            }
        }
        let newly_focused = focused.clone().filter(|_| self.focused_node != focused);
        self.focused_node = focused;
        newly_focused
    }
}

/// One Flow node's focus handle and its activation seam.
///
/// Activation moves the frozen graph's cursor and retargets the open detail
/// panel at the same issue. The epic and the layout are untouched, so the
/// strip stays on the graph it opened with and only the panel follows.
///
/// The cursor move is the gate. It already refuses a re-click on the cursor
/// and any id outside the frozen graph, so hanging the panel request off its
/// result is what keeps a re-click free of a request rather than sending one
/// that happens to produce the same view.
fn flow_node_control(
    focus: FocusHandle,
    workspace_id: WorkspaceId,
    boards: Arc<Mutex<BeadsBoards>>,
    panels: Arc<Mutex<BeadsPanels>>,
) -> FlowNodeControl {
    let hover_boards = Arc::clone(&boards);
    FlowNodeControl {
        focus: focus.tab_stop(true),
        on_activate: Arc::new(move |issue_id, window, _app| {
            let Ok(mut boards) = boards.lock() else { return };
            if !boards.move_flow_cursor(workspace_id, &issue_id) {
                return;
            }
            drop(boards);
            if let Ok(mut panels) = panels.lock() {
                panels.navigate_to_issue(workspace_id, &issue_id);
            }
            window.refresh();
        }),
        on_hover: Arc::new(move |issue_id, entered, window, _app| {
            let Ok(mut hovered) = hover_boards.lock() else { return };
            if !hovered.set_flow_hover(workspace_id, &issue_id, FlowHoverSource::Pointer, entered) {
                return;
            }
            drop(hovered);
            // One refresh per real change repaints every node and wire
            // together, so entering and leaving each land in a single frame.
            window.refresh();
        }),
    }
}

/// The Flow band's `← LANES`/`LANES` exit controls: real pointer, keyboard,
/// and AccessKit Buttons that return to A2 (specs/028's Flow return
/// controls). Both share this one callback -- the destination is identical.
fn flow_band_control(
    back_focus: FocusHandle,
    lanes_focus: FocusHandle,
    workspace_id: WorkspaceId,
    boards: Arc<Mutex<BeadsBoards>>,
) -> FlowBandControl {
    FlowBandControl {
        back_focus: back_focus.tab_stop(true),
        lanes_focus: lanes_focus.tab_stop(true),
        on_exit: Arc::new(move |window, _app| {
            let Ok(mut boards) = boards.lock() else { return };
            if boards.exit_flow(workspace_id) {
                window.refresh();
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use scribe_common::protocol::{
        BeadsBoardItem, BeadsBoardSnapshot, BeadsBoardState, BeadsEpicGraph, BeadsEpicGraphOutcome,
        BeadsGraphNode,
    };

    use super::*;
    use crate::beads_board::CollapsedLaneState;

    const EPIC: &str = "focus-epic";

    fn card(id: &str) -> BeadsBoardItem {
        BeadsBoardItem {
            id: id.into(),
            title: format!("Card {id}"),
            priority: 1,
            blocker_ids: Vec::new(),
            parent_epic_name: Some("Focus epic".into()),
            parent_epic_id: Some(EPIC.into()),
            updated_at: String::new(),
        }
    }

    fn ready(ids: &[&str]) -> BeadsBoardState {
        let snapshot = BeadsBoardSnapshot {
            ready: ids.iter().map(|id| card(id)).collect(),
            ..Default::default()
        };
        BeadsBoardState::Ready { snapshot, stale: false, refresh_error: None }
    }

    fn graph(ids: &[&str]) -> BeadsEpicGraphOutcome {
        let nodes = ids
            .iter()
            .map(|id| BeadsGraphNode {
                id: (*id).into(),
                title: format!("Node {id}"),
                priority: 1,
                status: "open".into(),
                queue: BeadsIssueQueue::Ready,
                assignee: None,
                updated_at: "2026-08-18T00:00:00Z".into(),
            })
            .collect();
        BeadsEpicGraphOutcome::Graph(Box::new(BeadsEpicGraph {
            epic_id: EPIC.into(),
            epic_title: "Focus epic".into(),
            closed: 0,
            total: 2,
            nodes,
            edges: Vec::new(),
        }))
    }

    /// One workspace with two eligible rows, and the stores a sync reads.
    struct Fixture {
        workspace: WorkspaceId,
        boards: Arc<Mutex<BeadsBoards>>,
        panels: Arc<Mutex<BeadsPanels>>,
    }

    impl Fixture {
        fn new() -> Self {
            let workspace = WorkspaceId::new();
            let mut boards = BeadsBoards::default();
            boards.set_flow_enabled(true);
            let _ = boards.update(workspace, ready(&["a", "b"]));
            Self {
                workspace,
                boards: Arc::new(Mutex::new(boards)),
                panels: Arc::new(Mutex::new(BeadsPanels::default())),
            }
        }

        fn enter_flow(&self) {
            let mut boards = self.boards.lock().expect("board store");
            boards.request_card_flow(self.workspace, &card("a"));
            assert!(boards.apply_epic_graph(self.workspace, EPIC, graph(&["a", "b"])));
        }

        /// One frame's sync with this workspace's board visible or not.
        fn sync(
            &self,
            focus: &mut BoardFocus,
            visible: bool,
            window: &Window,
            cx: &App,
        ) -> Vec<(WorkspaceId, String)> {
            let visible = if visible { vec![(self.workspace, true)] } else { Vec::new() };
            focus.sync(
                BoardFocusSync { visible: &visible, boards: &self.boards, panels: &self.panels },
                window,
                cx,
            )
        }
    }

    /// Whether two frames handed a Flow node the same control: the same
    /// focus handle and the same handlers, which is what the strip's cache
    /// diff compares.
    fn same_control(ours: &FlowNodeControl, theirs: &FlowNodeControl) -> bool {
        ours.focus == theirs.focus
            && Arc::ptr_eq(&ours.on_activate, &theirs.on_activate)
            && Arc::ptr_eq(&ours.on_hover, &theirs.on_hover)
    }

    /// The point of the cache: a frame that changes nothing hands back the
    /// very handles the last one did, or Tab order would reset every repaint.
    #[gpui::test]
    fn an_unchanged_frame_hands_back_the_same_handles(cx: &mut gpui::TestAppContext) {
        let fixture = Fixture::new();
        fixture.enter_flow();
        let mut focus = BoardFocus::default();
        let window = cx.add_empty_window();
        window.update(|window, app| {
            fixture.sync(&mut focus, true, window, app);
            let tabs = focus.lane_tabs(fixture.workspace).expect("visible board has lane tabs");
            let rows = focus.rows(fixture.workspace);
            let nodes = focus.flow_nodes(fixture.workspace);
            let band = focus.flow_band(fixture.workspace, &fixture.boards, app);
            assert_eq!(rows.len(), 2);
            assert_eq!(nodes.len(), 2);

            fixture.sync(&mut focus, true, window, app);

            assert_eq!(focus.lane_tabs(fixture.workspace), Some(tabs));
            assert_eq!(focus.rows(fixture.workspace), rows);
            let again = focus.flow_nodes(fixture.workspace);
            assert!(nodes.iter().all(|(id, control)| same_control(control, &again[id])));
            let band_again = focus.flow_band(fixture.workspace, &fixture.boards, app);
            assert_eq!(band_again.back_focus, band.back_focus);
            assert_eq!(band_again.lanes_focus, band.lanes_focus);
        });
    }

    #[gpui::test]
    fn a_row_keeps_its_handle_only_while_its_card_is_eligible(cx: &mut gpui::TestAppContext) {
        let fixture = Fixture::new();
        let mut focus = BoardFocus::default();
        let window = cx.add_empty_window();
        window.update(|window, app| {
            fixture.sync(&mut focus, true, window, app);
            let before = focus.rows(fixture.workspace);

            let _ = fixture
                .boards
                .lock()
                .expect("board store")
                .update(fixture.workspace, ready(&["a"]));
            fixture.sync(&mut focus, true, window, app);

            let after = focus.rows(fixture.workspace);
            assert_eq!(after.len(), 1);
            assert_eq!(after.get("a"), before.get("a"));
        });
    }

    /// Flow handles live exactly as long as the strip is in Flow, so a
    /// re-entered strip starts from fresh Tab stops rather than stale ones.
    #[gpui::test]
    fn leaving_flow_drops_its_handles_and_re_entry_builds_new_ones(cx: &mut gpui::TestAppContext) {
        let fixture = Fixture::new();
        fixture.enter_flow();
        let mut focus = BoardFocus::default();
        let window = cx.add_empty_window();
        window.update(|window, app| {
            fixture.sync(&mut focus, true, window, app);
            let first = focus.flow_nodes(fixture.workspace);
            let band = focus.flow_band(fixture.workspace, &fixture.boards, app);
            let tabs = focus.lane_tabs(fixture.workspace);

            assert!(fixture.boards.lock().expect("board store").exit_flow(fixture.workspace));
            fixture.sync(&mut focus, true, window, app);
            assert!(focus.flow_nodes(fixture.workspace).is_empty());
            assert_eq!(focus.lane_tabs(fixture.workspace), tabs, "lanes keep their own stops");

            fixture.enter_flow();
            fixture.sync(&mut focus, true, window, app);
            let second = focus.flow_nodes(fixture.workspace);
            assert_eq!(second.len(), 2);
            assert!(first.iter().all(|(id, control)| control.focus != second[id].focus));
            let band_again = focus.flow_band(fixture.workspace, &fixture.boards, app);
            assert_ne!(band_again.back_focus, band.back_focus);
        });
    }

    #[gpui::test]
    fn a_board_that_stops_being_visible_loses_every_handle(cx: &mut gpui::TestAppContext) {
        let fixture = Fixture::new();
        fixture.enter_flow();
        let mut focus = BoardFocus::default();
        let window = cx.add_empty_window();
        window.update(|window, app| {
            fixture.sync(&mut focus, true, window, app);
            assert!(focus.lane_tabs(fixture.workspace).is_some());

            fixture.sync(&mut focus, false, window, app);

            assert!(focus.lane_tabs(fixture.workspace).is_none());
            assert!(focus.rows(fixture.workspace).is_empty());
            assert!(focus.flow_nodes(fixture.workspace).is_empty());
        });
    }

    /// Keyboard focus reaches the store through the same pass: a focused
    /// collapsed-lane control opens its drawer, and a Flow node is reported
    /// for scrolling once, on the frame it gains focus.
    #[gpui::test]
    fn keyboard_focus_is_folded_into_the_board_store(cx: &mut gpui::TestAppContext) {
        let fixture = Fixture::new();
        let mut focus = BoardFocus::default();
        let window = cx.add_empty_window();
        window.update(|window, app| {
            fixture.sync(&mut focus, true, window, app);
            let (blocked_tab, _) = focus.lane_tabs(fixture.workspace).expect("lane tabs");
            window.focus(&blocked_tab, app);
            fixture.sync(&mut focus, true, window, app);
            assert_eq!(
                fixture
                    .boards
                    .lock()
                    .expect("board store")
                    .collapsed_lane_state(fixture.workspace, BeadsIssueQueue::Blocked),
                Some(CollapsedLaneState::Open)
            );

            fixture.enter_flow();
            assert!(fixture.sync(&mut focus, true, window, app).is_empty());
            let node = focus.flow_nodes(fixture.workspace)["b"].focus.clone();
            window.focus(&node, app);
            assert_eq!(
                fixture.sync(&mut focus, true, window, app),
                [(fixture.workspace, "b".to_owned())]
            );
            assert!(focus.flow_node_has_focus(window));
            assert!(
                fixture.sync(&mut focus, true, window, app).is_empty(),
                "a node that already had focus is not reported again"
            );
            let boards = fixture.boards.lock().expect("board store");
            let flow = boards.flow(fixture.workspace).expect("flow open");
            assert_eq!(flow.hovered_issue_id.as_deref(), Some("b"));
        });
    }
}
