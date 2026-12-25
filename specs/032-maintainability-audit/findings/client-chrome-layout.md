# Audit findings: client-chrome-layout

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Three layers.
(1) Split-tree models: layout.rs = pure pane tree (LayoutNode/LayoutTree, PaneId allocator, Rect, directional focus); divider.rs = pane divider geometry; workspace_layout.rs = pure window tree (WindowNode/WindowLayout, WorkspaceSlot with a per-region tab list, workspace dividers, a second copy of directional focus); pane_tree.rs / workspace_tree.rs = gpui Entity wrappers that emit change events. The live owner is PaneShell (pane_shell.rs, bin crate): one Entity<WorkspaceTree> used only for topology + slot metadata, plus four maps keyed by tab SessionId (trees, tab_regions, focused, shown_tabs). The tab strip itself lives in TabSessions (tab_session.rs) behind a Mutex written by the IPC reader. Wire/disk twins: WorkspaceTreeNode/PaneTreeNode (scribe-common, with the shared extract/insert/swap ops the server also uses) and WorkspaceLayoutSnapshot/PaneSnapshot (restore_state.rs).
(2) Chrome: titlebar.rs = retained TitlebarView (index-addressed tabs, keyboard focus handles, drag state) plus shared paint helpers; lower regions' tab bars are rendered inline by TerminalView in main.rs. tab_bar.rs = TabData/colors; painted_tabs.rs = painted-geometry store; tab_drop_motion.rs = tweens; status_bar.rs / prompt_bar.rs = pure model + render lowering; workspace_drag.rs / workspace_transfer.rs = pure state machines.
(3) Persistence: window_state.rs = per-window geometry TOML (WindowGeometry, legacy migrations, WindowRegistry); restore_state.rs = RestoreStore (index.toml + per-window snapshot, lock file, claims); restore_replay.rs = snapshot <-> WindowLayout conversion, launch queue, grid sizing; monitor.rs = X11/EWMH; window_lifecycle.rs = close/quit state.

## chrome-tab-strip-dual-renderer-1: A tab strip is implemented twice (TitlebarView for top-row regions, inline TerminalView code for lower regions) and the two copies change together

- **Lane:** maintainability (change amplification / duplicated source of truth)
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 5/5, confidence 4/5; effort L; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/titlebar.rs:1430 (TitlebarView::render_tab)`
- `crates/scribe-client/src/titlebar.rs:1361 (render_tab_children)`
- `crates/scribe-client/src/titlebar.rs:484 (TabChildren::attach)`
- `crates/scribe-client/src/titlebar.rs:1710 (render_group_badge)`
- `crates/scribe-client/src/titlebar.rs:436 (DragState)`
- `crates/scribe-client/src/titlebar.rs:844 (update_drag)`
- `crates/scribe-client/src/main.rs:11444 (TerminalView::render_region_bar)`
- `crates/scribe-client/src/main.rs:11746 (render_region_bar_tab)`
- `crates/scribe-client/src/main.rs:11654 (region_tab_interactions)`
- `crates/scribe-client/src/main.rs:2611 (RegionTabDragState)`
- `crates/scribe-client/src/main.rs:11397 (update_region_drag)`

**Evidence**

Both renderers build the same tab cell by hand: role/aria, flex_grow(1)/flex_basis(TAB_WIDTH)/min_w(tab_min_width)/max_w(TAB_MAX_WIDTH), tab_surface card, drag_placeholder, painted probe, then mark -> device -> agent glyph -> AI dot -> truncated title -> suffix -> mirror -> close (titlebar.rs:1460-1503 and 484-497 vs main.rs:11788-11831). The project pill with its Beads button is also written twice (titlebar.rs:1723-1790 vs main.rs:11496-11589), and so is the drag state machine (DragState/update_drag vs RegionTabDragState/update_region_drag, both calling reorder_target_index with the same centre test). The lower-bar copy carries five comments of the form 'Same as the titlebar' / 'as in the titlebar' / 'Same rule as the titlebar'.
Receipts: git log -L on render_region_bar + render_region_bar_tab since July gives 22 commits, and 20 of them also touch titlebar.rs. The xray lists render_region_bar (35) and render_region_bar_tab (33) as the 7th and 9th most-churned functions in main.rs; titlebar.rs has 35 commits / 9 fix commits. Three fix commits exist only to bring the copies back in step: a682d93a ('Render both tab-bar paths with compact centered text'), 243984d1 ('unify Beads badge icons ... in both titlebar and lower-region badges'), 772aa527 ('lower-bar reorder, which now uses the titlebar's centre test').

**Why it matters**

Any tab-level change (new indicator, glyph, a11y label, sizing rule, drag rule, hover affordance) must be made in titlebar.rs and again in main.rs, with different addressing (index + events vs SessionId + direct view calls). A change made in one place leaves the window with top-row tabs and lower-row tabs behaving differently, which is the class the three fix commits above repaired. The copies have already drifted in small ways: the titlebar draws an absolute boundary mark and keeps close always mounted; the lower bar uses border_r_1 and mounts close only on the focused tab.

**What the auditor ruled out**

lat.md/client.md:2491 documents the split as intended ('carries the legacy client's per-workspace tab bar ... minus keyboard tab stops') and says both renderers use the same row, so visual parity is the stated goal and only keyboard chrome is meant to differ. Shared helpers already exist in titlebar.rs (tab_surface, tab_foreground, project_header, focus_mark, drop_gap, narrowed_slot, drag_placeholder) and painted_tabs.rs unified geometry in 772aa527, so the direction is established; what remains duplicated is the cell skeleton, the content ordering, the pill and the drag state. I did not find a spec that requires the lower bar to stay inline in TerminalView.

**Proposed change**

Step 1 (M, behaviour-preserving): in titlebar.rs make the paint skeleton public and single: `pub fn tab_cell(tab: &TabData, colors: &TabBarColors, id: ElementId, in_hand: bool, card: Option<Rgba>) -> Stateful<Div>` (a11y + flex sizing + surface + placeholder), promote `TabChildren` to a pub `TabContent::for_tab(tab, colors)` whose `attach(el, mirror, close)` owns the child order, and `pub fn project_pill(badge, colors, separated, label: Stateful<Div>, beads: Option<Stateful<Div>>)`. render_tab and render_region_bar_tab then only attach listeners and their own mirror/close nodes.
Step 2 (L): replace DragState and RegionTabDragState with one `TabReorderDrag { session_id, origin, current, grab_offset, reordered, left_bar }` in tab_bar.rs with a pure `advance(cursor, painted_run) -> Option<(from, to)>`, used by both.
Step 3 (optional, L): a per-region `TabStripView` entity keyed by SessionId that the titlebar hosts for top-row regions and the shell hosts for lower ones.
Ratchets: steps 1-2 add no lib module (titlebar.rs and tab_bar.rs are already wired), and LayoutAction dispatch stays in main.rs, so check-reachability and the parity inventory are unaffected. If region-bar code later moves out of main.rs it should go to a bin submodule declared with `mod region_bar;`, which check-reachability.sh already follows (lines 185-195).

**Pinned by**

titlebar.rs unit tests (drag_reorders_the_tab_and_emits, slot_swaps_track_the_dragged_tabs_centre, drag_stays_inside_its_workspace_group, accessibility_ids_are_unique_and_follow_reordered_tabs, painted_tab_boxes_read_the_frame_that_painted_them); tests/e2e/visual/titlebar.sh (PR-blocking, measures the glyph box in both bars); tests/e2e/visual/workspace-split.sh; tests/e2e/visual/window-chrome-bands.sh. A new unit test for TabReorderDrag::advance is needed for step 2.

**Enables / depends on**

Shrinks two of main.rs's top-10 churn functions; prerequisite for moving region-bar rendering out of the TerminalView impl.

**Reviewer: what was re-checked**

Re-read both renderers. Titlebar cell: crates/scribe-client/src/titlebar.rs:1460-1503, child order in TabChildren::attach :484-497, pill :1723-1790, drag :436-452 and :844-874. Lower bar: crates/scribe-client/src/main.rs:11788-11831 (same flex_grow/flex_basis(TAB_WIDTH)/min_w(tab_min_width)/max_w(TAB_MAX_WIDTH), tab_surface, drag_placeholder, probe, then mark->device->agent->AI dot->truncated title->suffix->mirror->close), pill :11496-11589 (near line-for-line with the titlebar pill), drag :2611-2624 and :11397-11432. Six 'same as the titlebar' style comments in the lower-bar code (:11410, :11428, :11468, :11773, :11810, :11823). I re-ran the receipt: git log -L over render_region_bar + render_region_bar_tab since 2026-07-01 gives 22 commits, 20 of which also touch titlebar.rs. xray lists 35 and 33 for the two functions; churn.txt has titlebar.rs at 35 commits / 9 fix commits. Drift claims hold: the titlebar always mounts close with a visibility flag (:1394-1404) and draws tab_boundary_mark (:1490); the lower bar mounts close only when focused (main.rs:11787) and uses border_r_1 (:11807). Intent check: lat.md/client.md (the 'A region below the top row carries the legacy client's per-workspace tab bar' paragraph) says the lower bar paints 'the same project headers, frames, raised selection, flash, AI dot and context suffix as the titlebar, minus keyboard tab stops', so parity is the documented goal and only keyboard chrome is meant to differ. specs/029-workspace-drag-tearout.md repeatedly specifies behaviour 'on both bars', which confirms the amplification is routine. Nothing in .beads/interactions.jsonl, specs/017 or specs/022 tracks it.

**Reviewer: corrections**

a682d93a's subject is 'fix: show compact AI context on every tab'; the quoted 'Render both tab-bar paths...' is from its body, and it changed only 2 lines in each of main.rs and titlebar.rs. The slot decision of the drag is already shared (tab_bar::reorder_target_index, called at titlebar.rs:865 and main.rs:11416); what is duplicated in the drag is about 15 lines of glue per side plus the state struct, not the centre-test logic. xray rank '7th and 9th' counts the header line; they are the 6th and 8th entries.

**Reviewer: assessment of the proposal**

Step 1 (shared tab cell skeleton, content order, project pill) is sound and carries most of the payoff. Constraints the shared builder must leave to callers: the titlebar adds track_focus, aria_position_in_set/size_of_set, a keyboard focus ring and hover from entity state (self.hovered_tab); the lower bar adds .group(hover_group), a CSS-style hover background, cursor_pointer and the border_r separator, and attaches interactions between the probe and the content children (main.rs:11817). Child order is paint and hit-test order in GPUI, so this is not compiler-checkable; it needs tests/e2e/visual/titlebar.sh (PR-blocking, measures both bars) plus workspace-split.sh. Step 2 (one TabReorderDrag) has low payoff for L effort: the two sides differ in addressing (index + TitlebarEvent::ReorderTab vs SessionId + direct shared.tabs.reorder), geometry source (tab_geometry(start, origin_x) vs painted_tabs.tab()) and where 'left the bar' lives (DragState.left_bar vs tab_subtree_drag.left_source_bar at main.rs:11699). I would do Step 1 only (M) and defer Steps 2-3. Ratchets: Step 1 adds pub fns to the already-wired titlebar module, so check-reachability and the parity inventory are unaffected; lat.md client sections naming render_region_bar_tab need updating and `lat check` rerun.

## chrome-legacy-tab-model-2: WindowLayout/WorkspaceTree still carry the winit client's per-region tab model and event emitters; none of it is live, and fixes keep landing on it

- **Lane:** maintainability (dead weight / parallel model of one concept)
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk low
- **Auditor scores:** Interest 4/5, Exposure 3/5, confidence 5/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/workspace_layout.rs:48 (WorkspaceSlot.tabs / active_tab)`
- `crates/scribe-client/src/workspace_layout.rs:64 (TabState)`
- `crates/scribe-client/src/workspace_layout.rs:168 (WindowLayout::add_tab)`
- `crates/scribe-client/src/workspace_layout.rs:215 (WindowLayout::remove_tab)`
- `crates/scribe-client/src/workspace_layout.rs:964 (layout_node_to_pane_tree)`
- `crates/scribe-client/src/workspace_tree.rs:26 (WorkspaceTreeEvent)`
- `crates/scribe-client/src/workspace_tree.rs:276 (WorkspaceTree::report)`
- `crates/scribe-client/src/pane_tree.rs:131 (PaneTree::changed)`
- `crates/scribe-client/src/pane_shell.rs:270 (PaneShell fields)`
- `crates/scribe-client/src/pane_shell.rs:483 (PaneShell::wire_tree)`
- `crates/scribe-client/src/pane_shell.rs:1427 (restore_snapshot scratch layout)`
- `crates/scribe-client/src/pane_shell.rs:1681 (pane_node_to_wire)`
- `crates/scribe-client/src/lib.rs:12 (module doc)`

**Evidence**

The live model is PaneShell: `trees: HashMap<SessionId, Entity<PaneTree>>` + tab_regions + shown_tabs + focused, with tabs in TabSessions. PaneShell::wire_tree's own doc says the shell keeps tabs 'in a window-wide strip rather than in the workspace model's per-region tab list' (pane_shell.rs:465-469). WorkspaceTree is read only for topology and slot name/accent/project_root.
Exhaustive grep of production call sites (test modules excluded): WindowLayout::{update_tab_session, is_workspace_empty, active_tab, active_tab_mut, split_workspace_with_id, update_split_direction_for}, WorkspaceSlot::{next_tab_index, prev_tab_index, tab_count, reorder_tab} and LayoutTree::swap_panes have 0 callers. WindowLayout::{add_tab, remove_tab} are called only from WorkspaceTree::{add_tab, remove_tab}, which have 0 callers; WorkspaceTree::{add_tab_with_pane_tree, set_active_tab} and its pane_to_session map likewise. WorkspaceTreeEvent and PaneTreeEvent have no subscriber or observer anywhere in the crates, yet WorkspaceTree::report re-serialises the tree on every mutation. About 19 pub methods, 2 event types and their tests are dead. rustc cannot flag them because every lib module is `pub mod`, and the reachability ratchet counts modules only (79/79 wired).
The only live use of `tabs: Vec<TabState>` is as a scratch format: restore_snapshot lowers live trees to wire (pane_node_to_wire), re-allocates PaneIds through add_tab_with_pane_tree, then snapshot_window_restore walks that scratch WindowLayout.
Receipts: cf56c6eb (fix, closes scribe-wv7y) repaired WindowLayout::remove_tab's active-index rule, justified by 'this model's active_tab rides ReportWorkspaceTree'; that method has no production caller and the real report is PaneShell::wire_tree. 49cd57d6 renamed TabState.focused_pane to restored_focused_pane because 'a same-named focused_pane invited a runtime read that returned whatever the last snapshot recorded'. workspace_layout.rs has 11 commits / 5 fix commits since July.

**Why it matters**

There are two answers to 'what tabs does a region have and which is active' (WorkspaceSlot vs TabSessions + PaneShell) and two wire lowerings with different rules for a pane without a session: layout_node_to_pane_tree fabricates `SessionId::new()` (workspace_layout.rs:971), pane_node_to_wire prunes. Anyone changing tab, active-tab or report behaviour has to work out which is live; the two commits above show effort already going to the dead one. The docs make it worse: lib.rs:12-17, the workspace_tree.rs module doc and lat.md/client.md:663-667 say WorkspaceTreeEvent::Report carries 'the exact WorkspaceTreeNode the client forwards to the server'. In the running client that payload has empty session_ids for every region. Subscribing to it as documented would send the server a tab-less tree, which it persists and replays on reconnect.
Second cost: because the trees sit in unobserved entities, 66 of PaneShell's 101 functions take `cx` only to call `.read(cx)`, and about 100 main.rs call sites pass it.

**What the auditor ruled out**

docs/solutions/conventions/pane-split-session-becomes-a-tab.md explains the history: the GPUI rebuild first collapsed to one tree per region, then restored per-tab trees inside PaneShell rather than in WindowLayout. lat.md/client.md:653-669 still describes the WindowLayout tab model as live and names remove_tab as riding the reported tree, which contradicts pane_shell.rs:462-482 and the call graph. restore_replay.rs:10-12 calls the WindowLayout use an interim port ('live-window wiring lands in a later bead'). I grepped main.rs and pane_shell.rs for subscribe/observe: 10 subscriptions, none to these entities. The server and scribe-test do not use these client types.

**Proposed change**

Step 1 (S): delete the zero-caller methods listed above with their tests, delete WorkspaceTreeEvent/PaneTreeEvent, `report()`, `changed()` and `pane_to_session`; correct lib.rs:12-17 and lat.md/client.md:653-669.
Step 2 (M): reduce WorkspaceSlot to region metadata {workspace_id, accent_color, name, project_root}. Move the scratch tab list into restore_replay.rs as `SnapshotDraft { regions: Vec<RegionDraft { workspace_id, active_tab, tabs: Vec<TabDraft { panes: LayoutTree, focused: PaneId }> }> }`; PaneShell::restore_snapshot fills it and RebuiltWindow carries it. layout_node_to_pane_tree, node_to_tree's tab branch and TabState go away, leaving pane_node_to_wire as the only LayoutNode->wire lowering.
Step 3 (M, optional): hold WindowLayout and LayoutTree by value in PaneShell and delete pane_tree.rs / workspace_tree.rs, removing `cx` from the read API. This drops two lib modules, so the module counts in tools/reachability-baseline.txt (79) must be updated in the same commit.

**Pinned by**

restore_replay.rs snapshot/rebuild round-trip tests; pane_shell.rs tests replayed_workspace_regains_its_project_root, region_reports_every_tab_and_which_is_active, a_pane_split_never_adds_a_strip_tab, tab_switch_swaps_the_whole_per_tab_tree, authoritative_tab_subtree_adoption_preserves_tree_order_active_tabs_and_focus; workspace_layout.rs rearrange/ratio tests (kept). The tests in workspace_tree.rs and the roundtrip_active_tab_index / roundtrip_pane_tree / remove_preceding_tab_keeps_the_shown_tab tests pin only the dead model and go with it.

**Enables / depends on**

Prerequisite for the generic split tree (chrome-split-tree-dup-4): WindowNode's leaf becomes plain metadata. Step 3 removes cx threading from PaneShell.

**Reviewer: what was re-checked**

Re-grepped every listed method across crates/ and checked each hit against the test-module start lines (workspace_layout.rs:1422, workspace_tree.rs:283, layout.rs:725). WindowLayout::{update_tab_session, is_workspace_empty, active_tab, active_tab_mut, split_workspace_with_id, update_split_direction_for}, WorkspaceSlot::{next_tab_index, prev_tab_index, tab_count, reorder_tab} and LayoutTree::swap_panes have no production caller. WindowLayout::add_tab/remove_tab are called only from WorkspaceTree::add_tab/remove_tab (workspace_tree.rs:145, :178), which have only test callers. No file outside pane_tree.rs/workspace_tree.rs mentions PaneTreeEvent or WorkspaceTreeEvent, yet WorkspaceTree::report (workspace_tree.rs:276-280) serialises the tree on each of 13 mutators. The live report is PaneShell::wire_tree (pane_shell.rs:483-518), whose doc (:465-469) says tabs live in a window-wide strip 'rather than in the workspace model's per-region tab list'; specs/016-gpui-client-rebuild/reachability-audit.md:118 names the same path as the wired one. The cf56c6eb receipt holds: at that commit and its parent, remove_tab already had no production caller and wire_tree already existed (git grep at cf56c6eb and cf56c6eb~1), so the fix 'because this model's active_tab rides ReportWorkspaceTree' landed on dead code. Doc drift confirmed: lib.rs:12-17, workspace_tree.rs:1-9 and lat.md/client.md 'Workspace Tree Model' describe the event payload as what the client forwards. Two lowerings with different unsessioned-pane rules confirmed: workspace_layout.rs:971 fabricates SessionId::new(), pane_shell.rs pane_node_to_wire prunes. Not tracked in .beads, specs/017 or specs/022.

**Reviewer: corrections**

(1) '66 of 101 functions take cx only to call .read(cx)': 101 functions is right, but 40 take `cx: &App` and 26 take `cx: &mut App` and update entities. (2) TabState is scratch in both directions, not only for snapshots: restore_replay.rs:472-498 builds a WindowLayout with tabs and PaneShell::adopt_restored (pane_shell.rs:1541-1551) reads slot.tabs and slot.active_tab back out. WindowLayout::set_active_tab, add_tab_with_pane_tree and active_tab_for_workspace_mut are therefore live (pane_shell.rs:1466, :1489, :1515; restore_replay.rs:487, :498); only the WorkspaceTree wrappers of the same names are dead. (3) report() and changed() are not pure dead weight, see proposal assessment.

**Reviewer: assessment of the proposal**

Step 1 as written would delete report()/changed() whole, and both also call cx.notify() (workspace_tree.rs:279, pane_tree.rs:133). The vendored GPUI records every entity read during a window draw and invalidates that window when the entity notifies (third_party/gpui-retained/gpui/src/app.rs:1080-1105 record_entities_accessed; App::notify filters through tracked_entities and calls invalidate_view). PaneShell reads both entities during TerminalView's draw, so those notify() calls currently guarantee a repaint after any tree mutation. Keep cx.notify() in each mutator and delete only the emit, the EventEmitter impls and the to_tree serialisation; otherwise repaint depends on every main.rs call site notifying by hand, which the compiler cannot check. The same coupling makes Step 3 (trees by value) medium risk, not low. Other costs: the event-counting tests in pane_tree.rs and workspace_tree.rs go or must be rewritten around cx.observe; those two files carry 14 `@lat:` anchors and lat.md links WindowLayout#remove_tab from client.md and protocol.md, so lat.md and `lat check` must be updated in the same change. Step 2 (move the scratch tab list into restore_replay as a draft type) is sound and pinned by the restore_replay round-trip and pane_shell snapshot/adopt tests. Step 3 changes the module counts in tools/reachability-baseline.txt, as the auditor notes. Recommended scope: Steps 1-2 with notify retained.

## chrome-pane-divider-wrong-split-3: Dragging a pane divider whose first subtree is itself a split resizes the inner split instead (pane ratio is targeted by first leaf only)

- **Lane:** stability (invariant in convention / fix applied to one copy only)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 2/5, Likelihood 4/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/layout.rs:481 (set_ratio_node)`
- `crates/scribe-client/src/divider.rs:97 (collect_dividers_inner, first_pane = first_leaf_of(first))`
- `crates/scribe-client/src/divider.rs:29 (Divider)`
- `crates/scribe-client/src/main.rs:12035 (TerminalView::drag_divider)`
- `crates/scribe-client/src/pane_shell.rs:1359 (PaneShell::set_pane_ratio)`
- `crates/scribe-client/src/workspace_layout.rs:1211 (set_workspace_ratio_in, the corrected twin)`

**Evidence**

A pane Divider identifies its split only by `first_pane = first_leaf_of(first)`. drag_divider calls set_pane_ratio(drag.first_pane, ratio) -> LayoutTree::set_ratio_for_pane -> set_ratio_node, which sets the ratio of the first split that has `target` as a DIRECT leaf child, recursing into `first` before `second`.
Failure scenario, from reading the code (not run; cargo is off-limits): split pane A side by side to get Split(H){A,B}; focus A and split it top/bottom to get Split(H){Split(V){A,C},B}. Both dividers now report first_pane = A. Dragging the vertical divider between the left column and B calls set_ratio_node(root, A, r): the root has no direct leaf A (its first child is a split, its second is B), so it recurses and sets the inner V split's ratio, using a ratio computed along the horizontal axis. The dragged divider does not move and the A/C boundary jumps.
The workspace-level twin was fixed for exactly this in a281b9a1: set_workspace_ratio takes both ids and matches `contains(first, first_ws) && contains(second, second_ws)`, with the doc 'Using both workspace IDs ensures the correct split is found even when the same leaf appears as the first leaf of nested splits' (workspace_layout.rs:1125-1131). The pane copy from 8b02ea7a never received it.

**Why it matters**

Trigger: any tab whose pane tree has a split as a split's first child, i.e. the user splits the original (first) pane again after an earlier split, then drags the outer divider. No data loss; the resize is applied to the wrong split, which then republishes wrong PTY sizes for the inner panes.

**What the auditor ruled out**

Checked for compensation in main.rs (press_divider/drag_divider, 12015-12062) and PaneShell::set_pane_ratio: none, the id goes straight through. Checked tests: pane_tree.rs set_ratio_clamps_out_of_range_values and divider.rs tests use only a two-leaf tree; tests/e2e/visual/pane-workspace-layout.sh phase 5 drags the divider of a single two-pane split. lat.md/test.md:6818 documents first_pane as the divider identity without mentioning nesting. Not found in .beads/interactions.jsonl. Trees where the nested split is the second child resolve correctly, which is the shape repeated splitting of the newest pane produces; that probably explains why it went unnoticed.

**Proposed change**

Give Divider and DividerDrag a `second_pane: PaneId` (first_leaf_of(second)) and replace set_ratio_for_pane/set_ratio_node with `LayoutTree::set_ratio_between(first: PaneId, second: PaneId, ratio)` that matches `contains_pane(first_subtree, first) && contains_pane(second_subtree, second)`, mirroring set_workspace_ratio_in. Thread the pair through PaneTree::set_ratio and PaneShell::set_pane_ratio.

**Pinned by**

New characterization test in layout.rs: build Split(H){Split(V){A,C},B}, take the outer divider from divider::collect_dividers, apply its drag, assert the outer ratio changed and the inner one did not. Extend pane-workspace-layout.sh phase 5 with a third pane if e2e coverage is wanted.

**Enables / depends on**

Disappears as a side effect of chrome-split-tree-dup-4 if that is done first.

**Reviewer: what was re-checked**

Traced the path end to end. divider.rs:97-112 gives every Divider only first_pane = first_leaf_of(first) (:106, :115-120). main.rs:12036-12063 drag_divider passes drag.first_pane straight to PaneShell::set_pane_ratio (pane_shell.rs:1359-1363) -> PaneTree::set_ratio (pane_tree.rs:117-123) -> LayoutTree::set_ratio_for_pane (layout.rs:274) -> set_ratio_node (layout.rs:481-495), which sets the first split that has the target as a direct leaf child, searching `first` before `second`. For Split(H){Split(V){A,C},B}: the root's children are a Split and Leaf(B), neither is Leaf(A), so it recurses into the inner split and sets that ratio with a value computed along the horizontal axis (divider::drag_ratio, divider.rs:84-90). hit_test_divider (divider.rs:61-63) returns the outer divider first, so it is the one grabbed. No compensation anywhere on the path. The shape is ordinary: split_node (layout.rs:382-407) replaces the target leaf with Split{old,new}, so split A, refocus A, split A again produces it; that is the normal way to build a left column or a 2x2 grid. The workspace twin does carry the fix (workspace_layout.rs:1125-1140, :1211-1228, both ids with contains checks). Tests use only two-leaf trees (divider.rs tests from :182; pane_tree.rs set_ratio test). Not in .beads/interactions.jsonl, specs/017 or specs/022. Not executed (cargo is off-limits); the conclusion is from reading pure, deterministic code.

**Reviewer: corrections**

The effect is stronger than 'resizes the inner split instead': in this shape the outer divider can never be moved by dragging, because every drag of it is redirected to the inner split. Commits a281b9a1 (2026-03-26) and 8b02ea7a (2026-03-25) are from the legacy winit client, so the pane-side bug predates the GPUI rebuild and was ported with the code; it is not a regression since July. drag_divider starts at main.rs:12036, not :12035.

**Reviewer: assessment of the proposal**

The fix works and the match is unique: for a split {F,S}, first_leaf(F) is in F and first_leaf(S) is in S, and no ancestor can match because both ids sit in the same child of any ancestor, so a pre-order search for contains(first, a) && contains(second, b) finds exactly the split the divider was collected from. Touch points: Divider and DividerDrag are pub structs with pub fields (divider.rs:29-51) built in divider.rs tests and consumed at main.rs:12031 and :12059; PaneTree::set_ratio and PaneShell::set_pane_ratio signatures change; lat.md/test.md documents first_pane as the divider identity and needs updating with `lat check`. No ratchet script is involved. It is a bug fix, so not behaviour-preserving, but it is pure logic that a unit test in layout.rs or divider.rs pins completely (nested tree, take the outer divider from collect_dividers, apply, assert the outer ratio changed and the inner did not). No smaller change gives the same result.

## chrome-split-tree-dup-4: The binary split tree and its geometry are implemented separately for panes and for workspaces (plus a third equalize in protocol.rs), and policy changes have to be made in each

- **Lane:** maintainability (duplicated logic that co-changes)
- **Reviewer verdict:** Partially confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 2/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/layout.rs:337 (split_rect)`
- `crates/scribe-client/src/layout.rs:512 (equalize_node)`
- `crates/scribe-client/src/layout.rs:565 (candidate_distance)`
- `crates/scribe-client/src/layout.rs:672 (wrapped_candidate_distance)`
- `crates/scribe-client/src/layout.rs:179 (MIN_RATIO/MAX_RATIO)`
- `crates/scribe-client/src/workspace_layout.rs:690 (split_rect)`
- `crates/scribe-client/src/workspace_layout.rs:1255 (equalize_workspace_node)`
- `crates/scribe-client/src/workspace_layout.rs:1275 (workspace_candidate_distance)`
- `crates/scribe-client/src/workspace_layout.rs:1369 (wrapped_workspace_candidate_distance)`
- `crates/scribe-client/src/workspace_layout.rs:1034 (workspace divider section)`
- `crates/scribe-client/src/workspace_layout.rs:874 (direction_from_protocol / direction_to_protocol)`
- `crates/scribe-client/src/divider.rs:123 (split_rects)`
- `crates/scribe-client/src/divider.rs:22 (MIN_DRAG_RATIO 'mirrors the layout tree clamp')`
- `crates/scribe-common/src/protocol.rs:2369 (equalize_workspace_tree_ratios)`
- `crates/scribe-client/src/restore_replay.rs:734 (snapshot_direction)`
- `crates/scribe-client/src/pane_shell.rs:1716 (wire_direction)`

**Evidence**

LayoutNode (leaf = PaneId) and WindowNode (leaf = WorkspaceSlot) are the same Leaf/Split{direction, ratio, first, second} shape with parallel helpers. split_rect exists three times, character-identical (dups.txt: layout.rs:337 == workspace_layout.rs:690 == divider.rs:124). The four-direction focus search exists twice (about 150 lines each: candidate_distance + best_candidate + wrapped_* in layout.rs:559-719 vs workspace_layout.rs:1271-1416). Divider struct, hit test and drag-ratio exist twice (divider.rs vs workspace_layout.rs:1034-1207). Leaf-count equalize exists three times (layout.rs:512, workspace_layout.rs:1255, protocol.rs:2369). The 0.1/0.9 clamp is written at 6 sites: two const pairs and four bare literals (workspace_layout.rs:902, 1002, 1114, 1222). SplitDirection is an isomorphic copy of protocol LayoutDirection with 4 hand-written converters, three of them the same client->protocol mapping.
Co-change receipts: a281b9a1 changed equalize to leaf-count in both layout.rs and workspace_layout.rs; d6c6bebc removed implicit equalize from 'PaneTree::split, PaneTree::close, WindowLayout::split_workspace and WindowLayout::remove_workspace'; ee9d7279 put it back on both. Two of pane_tree.rs's three commits since July are these paired edits.
Drift receipts: the ratio-targeting fix reached only the workspace copy (see chrome-pane-divider-wrong-split-3). Wrap-around focus derives its viewport differently (layout.rs:639 uses the bounding box of the rects, workspace_layout.rs:286 takes the caller's viewport). WindowLayout::rearrange_workspace converts WindowNode -> WorkspaceTreeNode, runs the shared ops, converts back, and guards the round trip with three production assert!s (workspace_layout.rs:496, 553, 582) on a function whose signature already returns Result<_, WorkspaceTreeError>.

**Why it matters**

A split-policy change (equalize rule, clamp range, focus wrap rule, divider hit band, ratio targeting) must be found and applied in 2-3 places in different files with different names (ranges_overlap vs ranges_overlap_ws). The equalize flip-flop was paid twice per flip, and the ratio-targeting fix was paid once and missed once.

**What the auditor ruled out**

lat.md/client.md:653 documents two trees as the design ('pane split tree ... workspace split tree') and workspace_layout.rs:270 says workspace focus 'Uses the same spatial rect algorithm as pane directional focus', so the logic is meant to be identical; nothing says the copies should diverge. The leaf payloads do differ (PaneId vs an owned slot), which is why I propose sharing geometry first and the node type second. The rubric's speculative-generality rule does not apply: there are two concrete instantiations today with a co-change history. Client-vs-server: the dups.txt hits between workspace_manager.rs:1820 and workspace_layout.rs:1739/1875 are test-fixture construction, not production logic; the structural ops both sides share already live once in scribe-common (extract/insert/swap, workspace_tree_contains, active_tab_index_after_departure).

**Proposed change**

Step 1 (S): in layout.rs add `impl Rect { pub fn split(self, direction, ratio) -> (Rect, Rect) }`, `pub const RATIO_RANGE` + `pub fn clamp_ratio(f32) -> f32`, and `pub use scribe_common::protocol::LayoutDirection as SplitDirection` (variant names match; delete the 4 converters). Replace the 3 split_rect copies and the 6 clamp sites.
Step 2 (M): generic free functions in layout.rs: `pub fn neighbor_in_direction<Id: Copy + Eq>(current: Id, direction: FocusDirection, rects: &[(Id, Rect)], wrap_within: Option<Rect>) -> Option<Id>` replacing both focus families; `pub struct SplitDivider<Id> { rect, direction, parent_rect, first, second }` with `hit_rect()`, `start_drag()`, `drag_ratio()` replacing divider.rs internals and workspace_layout.rs:1034-1207.
Step 3 (M, after chrome-legacy-tab-model-2): `pub enum SplitNode<L>` with rects/leaves/equalize/set_ratio_between/remove/split_leaf; `type LayoutNode = SplitNode<PaneId>`, `type WindowNode = SplitNode<WorkspaceSlot>`. Turn the three asserts in replace_topology into WorkspaceTreeError returns.
Keep everything in layout.rs so lib.rs's module list and tools/reachability-baseline.txt are unchanged.

**Pinned by**

layout.rs tests (directional_focus_*, next_pane_cycles_depth_first_and_wraps, close_pane_promotes_sibling_but_keeps_sole_root); workspace_layout.rs tests (workspace_focus_*, split_workspace_equalizes_ratios, remove_workspace_preserves_sibling_ratios, roundtrip_preserves_ratio, directional_move_*); divider.rs tests (all six); pane_tree.rs split_reequalizes_all_ratios; tests/e2e/visual/pane-workspace-layout.sh and workspace-split.sh. One behaviour question to settle and pin in step 2: which viewport wrap-around focus uses.

**Enables / depends on**

Step 3 needs chrome-legacy-tab-model-2 first. Makes chrome-pane-divider-wrong-split-3 structurally impossible.

**Reviewer: what was re-checked**

The duplication facts all hold. split_rect is character-identical at layout.rs:337-362, workspace_layout.rs:690-715 and divider.rs:123-148. The directional focus family exists twice (layout.rs:559-719 vs workspace_layout.rs:1271-1416). Divider struct, hit test and drag ratio exist twice (divider.rs:29-90, :151-180 vs workspace_layout.rs:1034-1207). Leaf-count equalize exists three times (layout.rs:512-524, workspace_layout.rs:1255-1265, scribe-common/src/protocol.rs:2369-2379). The 0.1/0.9 clamp is at two const pairs (layout.rs:179-182, divider.rs:22-25) and four literals (workspace_layout.rs:902, :1002, :1114, :1222). SplitDirection (layout.rs:55-61) is isomorphic to LayoutDirection (protocol.rs:2064-2070) with four converters (workspace_layout.rs:874, :882; restore_replay.rs:734; pane_shell.rs:1716). The three production asserts at workspace_layout.rs:496, :553, :582 are there. Where the finding is weaker is the co-change evidence. a281b9a1 is a March 2026 legacy-client commit, outside the since-July window. The two August commits (d6c6bebc, ee9d7279) changed the call sites that decide whether a split equalizes (PaneTree::split/close in pane_tree.rs, WindowLayout::split_workspace/remove_workspace, plus tests; I checked the hunks), not any of the duplicated geometry helpers. Since the July cutover layout.rs has 3 commits, divider.rs 4, pane_tree.rs 3, and none touches split_rect, the focus search, equalize_node or the clamp; workspace_layout.rs has had no commit since 2026-09-11. So the copied helpers have not co-changed in the audit window; by the rubric that is stable code with near-zero maintainability exposure. What keeps this from being an anti-finding is the drift that already produced a real defect (finding 3) and the differing wrap viewport (layout.rs:639 bounding box vs workspace_layout.rs:286-291 caller viewport).

**Reviewer: corrections**

The co-change receipts support only 'the equalize-on-split policy was flipped at pane and workspace call sites together'. Those sites sit at different layers (the PaneTree entity wrapper vs pure WindowLayout), and Steps 1-2 of the proposal would not have removed that double edit. 'Two of pane_tree.rs's three commits since July are these paired edits' is right, but they edited PaneTree::split, not layout.rs. The dups.txt line for the third copy is divider.rs:123/124 (fn at :123).

**Reviewer: assessment of the proposal**

Step 1 is cheap, compiler-checked and worth doing on its own: Rect::split, one clamp_ratio, and `pub use LayoutDirection as SplitDirection` (I checked there is no impl block or trait impl on SplitDirection anywhere in crates/, and variant names match, so the alias compiles and the four converters become identity). One ratchet-adjacent cost: lat.md/test.md links workspace_layout.rs#split_rect, so removing that fn needs a lat.md edit and `lat check`. Step 2 (generic neighbor_in_direction and SplitDivider<Id>) is behaviour-preserving for everything except the wrap viewport, which has to be decided first; for code with no churn since the port the payoff is small, though the generic divider would make finding 3's fix apply to both levels. Step 3 (SplitNode<L>) is the weakest: WindowNode's leaf variant is named Workspace, not Leaf, so a type alias forces every match site to change; it depends on finding 2; and it would still not unify the protocol.rs equalize, which operates on the wire type. I would do Step 1, fix finding 3 directly, and drop Step 3 unless the tree code starts changing again.

## chrome-restore-snapshot-version-5: Cold-restart snapshots carry a version nobody reads, and a snapshot this build cannot parse is deleted at startup

- **Lane:** stability (persistence evolution)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/restore_state.rs:66 (WindowRestoreState.version)`
- `crates/scribe-client/src/restore_state.rs:354 (RestoreStore::load_window, .ok())`
- `crates/scribe-client/src/restore_state.rs:390 (claim_first_window; the None arm at 418-423 removes the file)`
- `crates/scribe-client/src/restore_state.rs:145 (LaunchKind, internally tagged enum)`
- `crates/scribe-client/src/restore_replay.rs:176 (version: 1 written)`
- `crates/scribe-client/src/restore_replay.rs:725 (legacy_persisted_kind)`
- `crates/scribe-client/src/main.rs:17364 (ColdStart::resolve claims before the backend connects)`

**Evidence**

`version: 1` is written into every index and window file (restore_replay.rs:177, restore_state.rs:492) and never compared anywhere (grep for `.version` in restore_state.rs, restore_replay.rs, window_state.rs and main.rs finds no reader). load_window maps every failure to None: file missing, I/O error, or a TOML/serde error such as an unknown `kind`, `provider` or `tool` variant or a missing non-default field. claim_first_window treats None as 'File missing or corrupted — clean up': it removes the file and drops the id from the index. It does this for every entry in the index, on every non-remote client start (main.rs:17364).
Receipt that the constraint is real and currently handled by hand: 2c6936ad ('Persist Pi bindings in the legacy-readable shape') added legacy_persisted_kind, which rewrites LaunchKind::Ai{Pi} to ShellTool::Pi at save time 'so an older client (or an older build of this one) can still read the snapshot back', plus promote_pi_replay_launches to undo it on load. lat.md/client.md:275 records the same rule: 'without a disk schema change'.

**Why it matters**

The next LaunchKind/AiProvider/ShellTool variant or required field makes snapshots written by the new build unparseable by any older build. An older build started against the same state directory then deletes the saved layout of every window: a downgrade or rollback after an update, a bisect, or a dev binary, which per CLAUDE.md shares `~/.local/state/scribe` with the installed one. The loss is silent apart from a warn log and is noticed only at the next cold restart, when nothing is restored. Because 'incompatible' cannot be told from 'corrupt', each such change needs another write-time downgrade plus read-time promotion pair like the Pi one, and those shims never get a sunset.

**What the auditor ruled out**

lat.md/client.md:4826 documents 'Non-replayable and unreadable entries are still pruned at claim time', so pruning is intended; but that section's own motivation is that the last good snapshot must survive (it cites the v0.0.23->v0.1.0 layout loss), and it does not consider newer-schema files. Field additions are safe today: LaunchRecord flattens SessionPromptState with per-field defaults and RestoreIndex's new fields are #[serde(default)]. specs/017-audit-findings-triage/spec.md has no item on restore-snapshot schema. I did not find a beads entry.

**Proposed change**

1. `pub const RESTORE_SCHEMA_VERSION: u32 = 1;` and a `#[derive(Deserialize)] struct VersionProbe { version: u32 }` parsed first in load_window, which returns `enum Loaded { Ok(WindowRestoreState), Missing, Newer(u32), Unreadable(io::Error) }`.
2. In claim_first_window: Missing -> drop the index entry (as today). Newer -> leave file and index entry untouched and do not count it in `remaining`. Unreadable -> rename to `<id>.toml.unreadable` and drop the index entry instead of deleting.
3. Commit a golden fixture (`crates/scribe-client/tests/fixtures/restore-window-v1.toml`) with a test that it deserialises and re-serialises unchanged, so a rename or variant change fails CI and forces a version bump.
legacy_persisted_kind stays for Pi; future variants bump the version instead of adding another downgrade pair.

**Pinned by**

Existing: restore_state.rs claim_first_window_skips_non_replayable_and_reports_remaining and the claim/TTL tests; restore_replay.rs snapshot round-trip tests. New: golden v1 fixture test; a test that a `version = 2` file with an unknown kind survives claim_first_window on disk and in the index.

**Enables / depends on**

Lets future launch kinds be persisted natively instead of via downgrade/promote shims.

**Reviewer: what was re-checked**

restore_state.rs:66-73 declares WindowRestoreState.version; restore_replay.rs:177 writes `version: 1`; read_index_for_update writes 1 for a fresh index (restore_state.rs:492). Grep for `.version` in restore_state.rs, restore_replay.rs and window_state.rs returns nothing, and the main.rs hits are unrelated (update and find versions), so nothing reads it. load_window (restore_state.rs:354-356) is `read_toml(...).ok()`, so a missing file, an I/O error and a serde error all become None. claim_first_window's None arm (:418-423) calls remove_window and drops the id, for every index entry, under the comment 'File missing or corrupted'. LaunchKind is an internally tagged enum (:145-162), so an unknown `kind`, `provider` or `tool` value from a newer build is a parse error and takes that arm. It runs on every non-remote start (main.rs:17364 calls ColdStart::resolve, defined at main.rs:1443-1467). The compatibility constraint is already acknowledged in code: restore_replay.rs:719-731 legacy_persisted_kind rewrites Pi AI launches to ShellTool::Pi 'so an older client (or an older build of this one) can still read the snapshot back'. CLAUDE.md confirms dev and installed binaries share state. lat.md/client.md (claim section near line 4826) documents pruning unreadable entries as intended but in the context of keeping the last good layout; it does not consider newer-schema files. Not in specs/017, specs/022 or .beads.

**Reviewer: corrections**

main.rs:17364 is the call site; ColdStart::resolve itself is at main.rs:1443. 2c6936ad's subject is 'feat: track Pi launches and restores'; the quoted sentence is from its body. One more cause falls into the delete arm that the finding does not list: a transient read error (EACCES, EIO) on an intact file. RestoreIndex.version is equally unread; a newer index that fails to parse makes claim_first_window return None without deleting anything (:392), but upsert_index then fails on every flush.

**Reviewer: assessment of the proposal**

The version probe is correct going forward, with one limit the proposal should state: builds already shipped have no probe and will still delete any file they cannot parse, so the first schema-breaking variant still needs a legacy-shape shim for downgrade to pre-probe builds, or new-schema files must live where old builds never look (for example a versioned subdirectory). The probe only protects builds made after it lands. A smaller change gets most of the payoff: make load_window distinguish NotFound from every other failure and never delete a file it could not parse (leave it, or rename to `<id>.toml.unreadable`), dropping only the index entry; about 15 lines and no version logic. If Newer entries stay in index.windows they must be excluded from the returned `remaining` count (:431), or the parent fans out `--restore-child` processes that claim nothing. The golden fixture test is a good ratchet and costs nothing at runtime. All of it is unit-testable in restore_state.rs with the existing tempdir pattern, but it changes behaviour.

## chrome-window-geometry-furniture-6: WindowGeometry has become the per-window settings bag: each new persisted field costs ~7 edits, and its save path missed the atomic-write hardening

- **Lane:** maintainability (data clump / change amplification)
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 3/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/window_state.rs:131 (WindowGeometry)`
- `crates/scribe-client/src/window_state.rs:247 (on_desktop .. at_board_text_scale builders, 247-293)`
- `crates/scribe-client/src/window_state.rs:565 (geometry_from_bounds zero-fills each field)`
- `crates/scribe-client/src/window_state.rs:736 (WindowRegistry::save, std::fs::write)`
- `crates/scribe-client/src/main.rs:3233 (capture: 4 board getters + 6 chained builders, 3233-3265)`
- `crates/scribe-client/src/main.rs:7040 (restore site 1, 7040-7045)`
- `crates/scribe-client/src/main.rs:17537 (restore site 2, 17537-17544)`
- `crates/scribe-common/src/config.rs:2358 (write_atomic)`

**Evidence**

WindowGeometry now holds zoom, beads_pinned, beads_lane_pinned, beads_heights and beads_text_scale_steps beside the rect. Adding one such field touches: the struct field with #[serde(default)], the Default impl, the zero-fill in geometry_from_bounds, a dedicated builder (six exist; their docs say they exist because 'the private legacy-maximized field blocks struct-update syntax from outside this module'), a getter in the capture chain at main.rs:3233-3265, and two identical 4-line restore blocks (main.rs:7041-7044 and 17540-17543). There is also a field-order rule kept only in comments ('declared before restore_rect because TOML cannot carry a bare key after a table').
Receipt: five separate commits each paid this path: 54e174c1 (desktop), 461b53e8 (zoom), b21b7673 (pinned boards), 09ffaa85 (pinned lanes), 9b13fb36 (heights + text scale). window_state.rs has 15 commits / 6 fix commits since July.
Separately, 49cd57d6 moved config.toml, profiles.toml and restore snapshots to temp file + fsync + rename 'so a crash or full disk mid-write can no longer publish a truncated or empty file that the next load parses as defaults', but WindowRegistry::save still calls std::fs::write (window_state.rs:742). A truncated record fails to parse, load_saved returns None, and the window reopens at default size without its zoom and board pins.

**Why it matters**

The next per-window persisted preference repeats the 7-site edit. The duplicated restore block is the likely place to forget one: a field restored on the cold-start path but not on adopt_assigned_geometry comes back only for some windows.

**What the auditor ruled out**

The builder docs explain why capture goes through one record (each value 'rides the frame's equality check' so there is a single debounced write path). That is a sound design and the proposal keeps it. The TOML ordering comments reflect a real serializer constraint in older toml versions; Cargo.lock has toml 0.8.23 and 1.1.3 and I did not verify whether either still enforces it, so the proposal keeps the nested value ahead of restore_rect. The legacy shims (legacy_maximized, titlebar_normalized, NIL_MONITOR_ID) are small and tested; I am not proposing to remove them.

**Proposed change**

1. `#[derive(Default, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct BoardFurniture { pinned, lane_pinned, heights, text_scale_steps }` with serde renames to the existing keys, embedded as `#[serde(flatten)] pub boards: BoardFurniture` placed before restore_rect, so the on-disk keys are unchanged.
2. `BeadsBoards::furniture() -> BoardFurniture` and `BeadsBoards::restore(&BoardFurniture)`; one `WindowGeometry::with_boards(BoardFurniture)` replaces four builders; both restore sites call `boards.restore(&geometry.boards)`.
3. WindowRegistry::save writes through scribe_common::config::write_atomic (or a shared helper lifted from RestoreStore::write_toml_atomic).

**Pinned by**

window_state.rs tests pinned_boards_round_trip, pinned_lanes_round_trip, beads_height_and_text_scale_round_trip, zoom_level_round_trip, legacy_toml_deserializes_unnormalized, legacy_maximized_bool_folds_into_the_state. Add one golden-string test that a current record's TOML keys are byte-identical before and after the flatten.

**Reviewer: what was re-checked**

WindowGeometry (window_state.rs:131-195) carries zoom, beads_pinned, beads_lane_pinned, beads_heights and beads_text_scale_steps beside the rect. I counted the per-field edit sites for a board field: the struct field, the Default impl (:197-218), the zero-fill in geometry_from_bounds (:565-596, one commented line per field), a dedicated builder (:247-293, six in total, with docs blaming the private legacy_maximized field for blocking struct-update syntax), the capture chain (main.rs:3233-3265: one tuple of four getters plus chained builders) and two identical four-line restore blocks (main.rs:7041-7044 in adopt_assigned_geometry and main.rs:17540-17543 before window open). That is seven. The field-order rule exists only as comments (:168, :176, :192). churn.txt and fix-density.txt give window_state.rs 15 commits / 6 fix commits. The atomic-write gap is real: WindowRegistry::save uses std::fs::write (window_state.rs:742), while 49cd57d6's own message says it hardened config.toml, profiles.toml and restore snapshots against exactly this, and the same function family already uses write_atomic for remote zoom (main.rs:7294). A truncated record makes load_saved return None (:716-727), so the window opens at the default size without zoom or pins. Not tracked in .beads (only closed history about earlier WindowGeometry fields), specs/017 or specs/022.

**Reviewer: corrections**

None on the facts. On weight: this is a moderate data clump in a mid-churn file, and the stability half (non-atomic write) costs window size, zoom and board pins after a crash mid-write, not sessions or layout.

**Reviewer: assessment of the proposal**

The `#[serde(flatten)]` part is the risky piece and is not needed. Flatten switches the derive to map-based serialisation and buffered (Content) deserialisation; it has to coexist with the renamed, skip_serializing legacy_maximized field and with tuple arrays inside TOML, and key order would need a golden test to prove the file is unchanged. A smaller change gets the same reduction with no on-disk exposure: leave the four serde fields where they are and add an in-memory BoardFurniture value with WindowGeometry::boards() / with_boards(BoardFurniture) and BeadsBoards::furniture() / restore(&BoardFurniture). That removes three builders, collapses the capture tuple and replaces both restore blocks with one call, taking a new board field from seven edit sites to four, and it is checked by the compiler plus the existing round-trip tests (pinned_boards_round_trip, pinned_lanes_round_trip, beads_height_and_text_scale_round_trip). For the save path, scribe_common::config::write_atomic returns ScribeError while save returns StateError, so it needs an error mapping or reuse of RestoreStore::write_toml_atomic's helper; it also adds an fsync on the GPUI thread once per debounced geometry write, which the snapshot path already does. No ratchet script reads window_state.rs.

## chrome-restore-lock-ui-thread-7: The restore-index lock is an unbounded sleep loop taken on the GPUI thread, and its guard deletes the lock file even when it no longer owns it

- **Lane:** stability (concurrency & lifecycle)
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk medium
- **Auditor scores:** Severity 2/5, Likelihood 2/5, confidence 3/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/restore_state.rs:223 (RestoreStore::acquire_index_lock)`
- `crates/scribe-client/src/restore_state.rs:193 (impl Drop for RestoreIndexLock)`
- `crates/scribe-client/src/restore_state.rs:439 (lock_is_stale, 30 s)`
- `crates/scribe-client/src/restore_state.rs:323 (upsert_index)`
- `crates/scribe-client/src/main.rs:7323 (TerminalView::flush_snapshot_now)`
- `crates/scribe-client/src/main.rs:17364 (ColdStart::resolve -> claim_first_window)`

**Evidence**

acquire_index_lock loops: try create_new on bootstrap.lock; if it exists and is not older than 30 s, thread::sleep(10 ms) and retry, with no bound other than the staleness window. It is called from upsert_index and remove_from_index, which flush_snapshot_now and forget_restore_entry run synchronously on the GPUI thread (a `&mut self, cx: &mut Context<Self>` method on TerminalView) after every debounced layout change, and from claim_first_window at startup. The critical section includes an fsync (write_private_temp_file, sync_all).
RestoreIndexLock::drop removes the path unconditionally.

**Why it matters**

(a) Each window is its own process (the `--restore-child` fan-out). If one is SIGKILLed or OOM-killed between creating bootstrap.lock and its Drop, every other window's next snapshot flush blocks its UI thread in 10 ms sleeps until the lock turns 30 s old, and a client started in that window blocks before opening. A 30 s frozen terminal UI, but no data loss.
(b) If a holder stalls past 30 s inside the section (system suspend, a hung fsync), a second process steals the lock; when the first resumes, its Drop deletes the second process's lock file, a third can enter, and two read-modify-write cycles on index.toml overlap. The loser's window id is dropped from the index and that window is not offered for restore at the next cold start.
Both need an unlucky kill or stall inside a section that normally lasts milliseconds.

**What the auditor ruled out**

lat.md/client.md:491 and :547 document the lock and the 30 s reclaim as intended; neither mentions which thread waits or the unconditional remove. The lock file does hold its creation timestamp, so ownership could be checked. I confirmed the callers are on the GPUI thread by signature, not by tracing. specs/017 has no item on this lock.

**Proposed change**

1. Bound the wait: `acquire_index_lock(deadline: Duration)` returning `StateError::LockBusy` after about 250 ms for the flush path. flush_snapshot_now already logs and continues on upsert_index errors; keep layout_dirty_since set so the next debounce retries. Startup claim can keep the long wait.
2. Write a unique token (pid + timestamp) into the lock and have Drop remove the file only if it still contains that token.
3. Optional: move the save_window + upsert_index pair onto cx.background_executor(), since the snapshot value is already built before any I/O.

**Pinned by**

Existing lock_is_stale test (lat.md/test.md 'treats a bootstrap lock older than the 30 s window as stale'). New tests: a fresh foreign lock makes upsert_index return LockBusy within the deadline; a guard whose file was replaced does not remove the replacement.

**Reviewer: what was re-checked**

acquire_index_lock (restore_state.rs:223-237) loops on create_new with a 10 ms sleep and no bound other than the 30 s staleness test (lock_is_stale :439-454). RestoreIndexLock::drop removes the path unconditionally (:193-197). upsert_index and remove_from_index take the lock (:324, :344) and are called from TerminalView::flush_snapshot_now and forget_restore_entry (main.rs:7323-7372), which run on the GPUI thread: from the per-tick debounce (main.rs:7016-7018) and from finish_exit on quit (main.rs:6752-6753). claim_first_window takes it at startup before the window opens (restore_state.rs:391; main.rs:17364 -> :1444). The section includes write + sync_all + rename (:276-290). Several client processes do share the directory (`--restore-child` fan-out and server-named other windows, main.rs:1401-1467). lat.md/client.md:491 and :547 document the lock and the 30 s reclaim but not which thread waits or the unconditional unlink. Not in specs/017, specs/022 or .beads. Both failure paths need a kill or a stall inside a section that normally lasts milliseconds, so the auditor's low likelihood is right.

**Reviewer: corrections**

There is a second route to two holders that the finding misses and the proposed token check does not close: remove_stale_lock_if_needed (:469-479) checks staleness and then unlinks by path. Two waiters that both judge the same lock stale can interleave so that one removes it and creates a fresh lock, and the other then removes that fresh lock and creates its own. The damage from overlapping index writes is smaller than stated: flush_snapshot_now upserts on every flush, so a window dropped from index.toml is re-added at its next layout change; it is lost only if the process exits first.

**Reviewer: assessment of the proposal**

A bounded wait is right for the debounced flush but must not apply to the quit path: finish_exit calls flush_snapshot_now and then cx.quit() with no retry, and flush_snapshot_now clears layout_dirty_since on entry (main.rs:7324), so 'keep it set and retry' means restoring the dirty mark on LockBusy and keeping a long wait at quit. The pid+timestamp token narrows the Drop problem but leaves a check-then-unlink race and does not fix the stale-reclaim race above. A simpler and stronger alternative: hold an OS advisory lock with std::fs::File::lock on a persistent lock file (stable since Rust 1.89; the toolchain is pinned to 1.95, no new dependency). The kernel releases it when the holder dies, so the 30 s stale window, the steal and the Drop unlink all disappear, and a waiter blocks only for the real critical section. Its cost is mixed versions sharing the state directory: older builds still use the create_new protocol and would not be excluded, so it needs either a new lock file name (accepting no exclusion against old builds) or both protocols for a transition. Moving save_window + upsert_index to the background executor is the only option that removes fsync from the UI thread, but then the quit flush must be awaited before cx.quit(). The existing lock_is_stale test and the tempdir-based restore_state tests cover part of this; the concurrency behaviour itself is not something cargo test proves.

## Examined and found sound

- workspace_transfer.rs: WorkspaceTransfers and WorkspaceMoves look like parallel coordinators, but the divergence is documented ('Deliberately thinner') and principled. WorkspaceMoves has no timeout; the server answers every MoveWorkspace (ipc_server.rs:8485) and disconnected() clears the slot.
- workspace_drag.rs: pure idle/armed/dragging/tear phase machine with hysteresis constants and unit tests; no duplicated state found.
- painted_tabs.rs + tab_drop_motion.rs: single painted-geometry source for both tab bars, introduced by 772aa527 to replace slot arithmetic; this is the right direction and is reused by both renderers.
- tab_session.rs: region-scoped strip model; its departure rule is the shared scribe_common active_tab_index_after_departure, not a local copy.
- window_lifecycle.rs: explicit PendingShutdown / ExitReason enums rather than bool clusters; covered by tests.
- monitor.rs: Linux implementation plus a non-Linux stub module mirroring 15 functions; the standard cfg split, kept in step by the compiler.
- status_bar.rs / prompt_bar.rs: pure build_model + render lowering. Their fix commits are sizing and font issues with no shared root cause I could identify from history and outlines.
- restore_state.rs claimed / claimed_at_ms parallel vecs: looks like a data clump, but the doc explains it must survive an older client rewriting the index without the stamps, and normalize_claim_stamps realigns on every use.
- window_state.rs legacy shims (legacy_maximized, titlebar_normalized, NIL_MONITOR_ID): three small, tested migrations for the v0.1.0 cutover; cheap to keep.
- Client-vs-server tree overlap in dups.txt (workspace_manager.rs:1820 == workspace_layout.rs:1739/1875): test-fixture construction on both sides, not production logic. The structural ops both sides need (extract/insert/swap, workspace_tree_contains) already live once in scribe-common.
- restore_replay.rs restore_tab_snapshot only overwrites the tab's placeholder session id when a focused launch matched: looked like a keying bug, but ReplayLaunch.placeholder_session_id is never read by the shell; tabs are re-keyed by per-region FIFO order (PaneShell::ensure_tab_tree).

## Not covered

Outline only, not read in full: status_bar.rs, prompt_bar.rs, monitor.rs X11 internals, project_tabs.rs, tab_session.rs (reconcile and move_group), workspace_drag.rs bodies, titlebar.rs Render impl and standalone-badge rendering (1794-2060), and the inline test modules. pane_shell.rs and main.rs are outside my file list; I read only the parts that consume the in-scope models.

Two things seen there that belong to the main.rs / pane_shell auditor:
(1) Tab-to-region and shown-tab facts have two owners: TabSessions behind a Mutex written by the IPC reader, and PaneShell.tab_regions / shown_tabs on the GPUI thread, reconciled every frame by sync_tabs. PaneShell also keeps per-tab state in four parallel HashMaps that must be edited in lock-step in ensure_tab_tree, rekey_tab, drop_closed_tab_trees and rename_region.
(2) main.rs:8253 (report_workspace_tree) and main.rs:7332 (flush_snapshot_now) use `shared.tabs.lock().map(clone).unwrap_or_default()`. On a poisoned mutex this reports a tree with zero tabs to the server and, because the snapshot is then not replayable, deletes the window's restore snapshot via forget_restore_entry.

The wire convention 'pane_trees is parallel to session_ids, may be shorter, None means a single pane' is decoded independently on the client (pane_shell.rs:1780 wire_tab_pane_tree) and the server (workspace_manager.rs tree_tab_for_session, take_tab_subtree and insert_tab_subtree with pane_trees.resize). A shared accessor on WorkspaceTreeNode in scribe-common would remove that, but I did not audit the server side.

No code was executed. The pane-divider bug and the restore-deletion path are established by reading, not by a failing test.
