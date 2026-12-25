# Audit findings: client-beads-ci

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Client Beads UI = two shared stores + pure models + GPUI paint, wired through TerminalView.

- beads_board.rs (7,097; ~2,930 test lines): `BeadsBoards` store (18 workspace-keyed collections, 4 window-global gesture slots, flow fences, live-agent map) in `Arc<Mutex>` shared by the IPC reader thread (main.rs dispatch_server_message) and UI; `BeadsBoardColors`; `BeadsBoardRender` wiring; `BoardStrip` cached view with hand-written `same_inputs`; lane/tab/drawer/row paint.
- beads_board_a2.rs (1,833): GPUI-free A2 layout model plus 66 geometry consts mirrored from `.impeccable/mocks/a2a3-contract.json`. "A2" = the mock's normative design direction "A2 · Ledger + rail"; "A3" = Flow. Not a version suffix.
- beads_flow.rs (2,513): pure epic-graph layout (`layout_flow`), trace, presentation, Flow paint.
- beads_panel.rs (6,226): `BeadsPanels` store (11 workspace-keyed collections; guarded write queue, notices), `BeadsEditor` entity, `PanelLayer` cached view, detail paint.
- ci_bar.rs (1,668): `CiRunBars` keyed by repo root, model/layout/paint split.
- main.rs TerminalView: 8 per-workspace beads maps (strip/panel views, 4 focus caches, flow controls, focused node) + `ci_action_focus`, kept alive by 5 per-frame sync passes; 14 methods + 3 free fns of beads wiring.
- Contract chain: mock HTML -> gen-contract.py -> committed JSON -> hand-mirrored Rust consts + assert test; check-contract.py (in `just ready`, pre-commit, CI) adds regex ratchets over three fixed Rust paths.

State flow: closures lock a store, mutate, call `window.refresh()`; the root re-reads under lock, copies into wiring, diffs, mounts cached or live.

## beads-store-workspace-state-1: BeadsBoards keeps one workspace's board in 18 parallel collections with three hand-written, already divergent reset lists

- **Lane:** maintainability (god type / per-workspace state / invariants in convention (lenses 2, 3))
- **Reviewer verdict:** Partially confirmed; value 2/5; effort M; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 4/5, confidence 4/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/beads_board.rs:89-173 (struct BeadsBoards)`
- `crates/scribe-client/src/beads_board.rs:294-302 (set_flow_enabled)`
- `crates/scribe-client/src/beads_board.rs:639-698 (update, NotDetected block 647-671)`
- `crates/scribe-client/src/beads_board.rs:1289-1323 (retain_regions)`
- `crates/scribe-client/src/beads_board.rs:868-883 (arm_card_drag)`
- `crates/scribe-client/src/beads_board.rs:1046-1061 (arm_key_move)`
- `crates/scribe-client/src/beads_board.rs:1423-1453 (expire_hover)`
- `crates/scribe-client/src/beads_panel.rs:1192-1229 (BeadsPanels, set_enabled)`
- `crates/scribe-client/src/beads_panel.rs:1748-1763 (retain_regions)`
- `crates/scribe-client/src/beads_panel.rs:1823-1838 (sync_board NotDetected)`

**Evidence**

BeadsBoards holds 13 HashMap<WorkspaceId,_>, 2 HashSet<WorkspaceId>, optimistic_drops keyed (WorkspaceId, String), 2 VecDeques of workspace ids, and 4 Option gesture slots that each carry a workspace_id. A workspace's lifetime ends through three hand-enumerated lists that do not agree:
- retain_regions (16 retain lines) never clears `resize` or `card_key_move` for a dead workspace.
- update(NotDetected) (11 removes + exit_flow + 3 gesture checks) leaves that workspace's parked `flow_requests`.
- set_flow_enabled(false) clears 4 collections.
There is no reconnect reset at all (see beads-live-issues-reconnect-1). BeadsPanels repeats the shape: set_enabled clears 12 fields, retain_regions 11, sync_board(NotDetected) only 4, leaving in_flight_writes and write_deadlines for that workspace.
The mutually exclusive gestures are three Options cleared by hand in two functions ("the two gestures are never in flight together" is a comment at 1044-1045).
Receipts: beads_board.rs has 46 commits and 18 fix commits since July. 2b73f0c9 "fix: close stale Beads boards on workspace loss" added the NotDetected list after a leak. 61622326, 408b7740 and 01f41588 each added new per-workspace maps and had to extend the lists.

**Why it matters**

Every new per-workspace fact (the last four features each added one to three maps) needs a field plus a line in up to three reset lists plus the pending_* restore twin. Omitting one compiles and passes, then shows up as a stale board, drawer or request for a workspace that is gone. That is the bug class 2b73f0c9 fixed. The lists have drifted again; the current gaps happen to be inert.

**What the auditor ruled out**

Read the struct doc (83-87: keyed by workspace because a board is a region's furniture). That justifies per-workspace keying, not parallel maps. lat.md/client.md:1640-1652 documents that update and retain_regions clear workspace-owned state and names no reason for separate maps. pending_pins, pending_lane_pins and pending_heights are intentionally kept across retain_regions (restored pins wait for their region), so they must stay outside the per-workspace entry. Checked each current gap for a live bug: key_move(ws) filters by workspace, resize ends on mouse-up, and a stale flow request's reply is refused by the pending_flows fence, so I am not claiming a visible defect. 97 tests drive the store through public methods; only about 11 lines touch private fields.

**Proposed change**

All inside beads_board.rs, with no file move and public method signatures unchanged, so the lat.md refs and check-contract.py paths stay valid.
1. Add `struct WorkspaceBoard { state, retry_after, hover: Option<HoverLatch{sources, expires}>, pinned, lane_pin, lane_hover: Option<LaneHover{queue, sources, expires}>, height, lane_scroll, flow: Option<FlowView>, pending_flow, optimistic_drops: HashMap<String, OptimisticDrop> }` and `boards: HashMap<WorkspaceId, WorkspaceBoard>`.
2. Add `restored: HashMap<WorkspaceId, RestoredBoard{pin, lane_pin, height}>` to replace the three pending_* maps.
3. Add `enum Gesture { Idle, Resize(BoardResize), CardPress(..), CardDrag(..), KeyMove(..) }` to replace the four Options.
4. retain_regions becomes `boards.retain(..)` plus one gesture check. NotDetected becomes `*entry = WorkspaceBoard { state: NotDetected, ..default }`. Add `fn forget(&mut self, ws)` as the single place a workspace's state dies.
Apply the same shape to BeadsPanels (`WorkspacePanel`) as a follow-up.

**Pinned by**

The existing 97 tests in beads_board.rs (tests, flow_mode_tests, lane_tests, strip_cache_tests) through the public API; about 11 private-field assertions need mechanical edits. Add one characterization test before refactoring: after retain_regions(∅) and after update(ws, NotDetected), every public query for ws returns its default and take_flow_request() yields nothing for ws.

**Enables / depends on**

Makes beads-live-issues-reconnect-1 a one-line `reconnected()`. Simplifies beads-terminalview-wiring-1, since one visible/flow query per workspace replaces five.

**Reviewer: what was re-checked**

Re-read crates/scribe-client/src/beads_board.rs:89-173. The struct does hold 13 HashMap<WorkspaceId,_>, 2 HashSet, optimistic_drops keyed (WorkspaceId,String), 2 VecDeques and 4 Option gesture slots. The reset lists exist as described: set_flow_enabled (294-302), update/NotDetected (647-671), retain_regions (1289-1323). The cited gaps are real: retain_regions never touches `resize` or `card_key_move`, and NotDetected leaves that workspace's `flow_requests`. All are inert, as the auditor says: key_move() filters by workspace (1035-1037) and a stale graph reply is refused by the pending_flows fence (338). Not tracked in specs/017, specs/022 or .beads.

Three things weaken it:
- Part of the divergence is deliberate. NotDetected keeps the `states` entry and clears pending_pins/pending_lane_pins/pending_heights (655-657). retain_regions keeps the pending_* maps (documented at 96-98) and promotes them (1290-1302).
- The churn receipt is a construction burst. beads_board.rs commits per month: 41 in 2026-08, 4 in 2026-09, 1 in 2026-11, 0 in 2026-12. Exposure today is low, not 4.
- 2b73f0c9 added NotDetected handling as new behaviour ("Clear a pinned board and its active gestures when authoritative state becomes NotDetected"). It was not a forgotten line in a reset list, so the "same bug class" receipt is weak.

The BeadsPanels half is weaker still. sync_board(NotDetected) deliberately routes in-flight writes through reconcile_snapshot (beads_panel.rs:1825, 1635-1654) and otherwise lets the reply or deadline finish them. That is not a missed reset.

**Reviewer: corrections**

- retain_regions has 15 retain lines (1303-1317), not 16.
- I count 16 commits with a `fix` prefix on beads_board.rs since July, not 18.
- beads_board.rs has 91 #[test] attributes, not 97.
- BeadsPanels::set_enabled clears 13 fields (1214-1227), not 12.
- The 46 commits are 41 in August, 4 in September, 1 in November.
- 2b73f0c9 was a behaviour fix (stale pinned board on project loss), not a leak from a missed list entry.
- The mutually exclusive gestures are three (card_press, card_drag, card_key_move; 875-877, 1052-1054). `resize` is independent of them.

**Reviewer: assessment of the proposal**

Workable for BeadsBoards, but two parts of the sketch would change behaviour:
- `enum Gesture { .., Resize, .. }` makes a bar resize exclusive with an armed keyboard move. Today begin_resize does not clear card_key_move, and expire_hover reads resize and card_drag independently (1425-1436). The comment at 1118-1123 (scribe-uu2y) also warns against folding key-move into drag state. Only a three-state card-gesture enum is preserving.
- `WorkspaceBoard.state` must be `Option<BeadsBoardState>`. hover(), pin and restored pins create entries before any state arrives, and state()/needs_refresh()/detected() depend on absence (729-757). A fabricated default state would change needs_refresh and due_retry.

flow_open_order and flow_requests stay cross-workspace structures either way, so one "boards.retain" does not fully replace the list. About 11 test lines touch private fields (e.g. 4334-4390, 4555, 4806).

Smaller change with most of the payoff: a private `fn forget_workspace(&mut self, ws, drop_restored: bool)` called from retain_regions (per dead id) and from the NotDetected arm, plus the proposed characterization test. That is S effort and low risk. Do not apply the shape to BeadsPanels: most of its collections are keyed by (workspace, issue) or are intent queues with different lifetimes.

## beads-live-issues-reconnect-1: Flow live-agent halo survives a server reconnect and can never be cleared afterwards

- **Lane:** stability (lifecycle / swallowed state on reconnect (lens 4))
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 2/5, Likelihood 3/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/beads_board.rs:165-172 (live_issues)`
- `crates/scribe-client/src/beads_board.rs:442-459 (set_focused_issue, live_issue_ids)`
- `crates/scribe-client/src/main.rs:20083-20093 (IssueFocused arm)`
- `crates/scribe-client/src/main.rs:21254-21261 (welcome: panels.reconnected, boards.set_flow_enabled only)`
- `crates/scribe-server/src/ipc_server.rs:6582-6613 (clear_focused_issues_for_disconnect)`
- `crates/scribe-server/src/ipc_server.rs:7643-7665 (set_focused_issue early return when unchanged)`
- `crates/scribe-server/src/ipc_server.rs:9301 (LiveSession built with focused_issue: None)`

**Evidence**

`live_issues: HashMap<SessionId, String>` is written only by the IssueFocused arm and removed only by a server `IssueFocused{None}`. On reconnect the welcome handler calls `panels.reconnected()` and `ci.begin_replay()`, but for boards only `set_flow_enabled(beads_flow)`. That call keeps open Flow strips and `live_issues` whenever the capability is still offered.
The server clears its own binding when the owner connection drops (6582-6613), and a freshly built LiveSession starts at `focused_issue: None` (9301). After a reconnect the server holds None while the client holds Some(issue).
When that agent later ends, the server's `set_focused_issue(None)` hits `if session.focused_issue == issue_id { return }` (7654) and sends nothing.

**Why it matters**

Trigger path: an agent session reports issue_focused; the client paints the halo on that Flow node; the client's connection is replaced (server upgrade/handoff, crash, socket drop); the agent finishes. No clear frame can ever arrive. `live_issue_ids()` (the halo test is by issue id, beads_flow.rs:1079) keeps returning the issue, so every Flow strip containing it shows a running agent until the window is closed. lat.md/client.md:2439-2441 states the invariant this breaks: "a false [halo] would be a claim about a process that is not there".

**What the auditor ruled out**

Looked for any other clear: the only caller of BeadsBoards::set_focused_issue is main.rs:20089, and on_session_exited does not touch it. Confirmed the reconnect loop reuses the same Shared stores in-process (supervise_connection, main.rs:17736-17800). Confirmed no test covers reconnect for live_issues (tests at beads_board.rs:5387-5412 cover bind and clear only). Not verified: whether the old server's final clear frame can still be read by the client during an orderly handoff. On crash or kill it cannot. The server does not replay bindings on attach (no such send in set_focused_issue or the welcome path I read).

**Proposed change**

Add `BeadsBoards::reconnected(&mut self)` that clears `live_issues`, `pending_flows` and `flow_requests`; a request in flight on the dead connection can never be answered. Call it next to `panels.reconnected()` in the welcome arm at main.rs:21254-21261. Optionally also drop a session's entry in on_session_exited, so the client does not depend on frame ordering.

**Pinned by**

New unit test in beads_board.rs flow_mode_tests: bind session to issue, call reconnected(), assert live_issue_ids() is empty and flow_snapshot(..).live_issue_ids is empty. The existing lat.md test section "Focused issue events" (test.md:2485, 2997) covers the connected path.

**Enables / depends on**

Independent; trivially expressed after beads-store-workspace-state-1.

**Reviewer: what was re-checked**

Re-read every hop.
- Client: `live_issues` (beads_board.rs:172) is written only by set_focused_issue (442-453). Its only caller is the IssueFocused arm at main.rs:20083-20093.
- Welcome handler (main.rs:21254-21260): calls panels.set_enabled / set_write_enabled / reconnected, but for boards only set_flow_enabled, which clears nothing while the capability is still offered (294-302).
- The stores survive a redial: supervise_connection loops run_local_connection on the same ctx.shared (main.rs:17736-17810).
- Server: detach_client_window calls clear_focused_issues_for_disconnect (ipc_server.rs:6506, 6582-6613), which sets the registry to None after the connection is already gone. set_focused_issue early-returns when unchanged (7654). New and restored LiveSessions start at `focused_issue: None` (9301).

So after any reconnect the server holds None and the client holds Some. The later AiStateCleared or exit clear (15074-15085, 9999, 13508) hits the early return and sends nothing. The entry is also orphaned outright if the server died and the session no longer exists.

This contradicts documented intent. lat.md/server.md:794-800 says "an attached owner cannot retain a halo for a dead or detached agent ... no process restart or reconnect revives a claim". lat.md/client.md:2439-2441 calls a false halo worse than a missing one. No server-side replay of bindings on attach exists: the only IssueFocused send is ipc_server.rs:7663. Not tracked in specs/017, specs/022 or .beads. The only self-heal is the agent re-reporting the same issue after reconnect; only then can the later clear arrive.

**Reviewer: corrections**

- The symptom is visible only on a Flow strip whose graph contains that issue (beads_flow.rs:1079); lanes mode shows nothing.
- Scope is per window process, not global.
- The server test at ipc_server.rs:18006-18024 covers the server half of the disconnect clear only; nothing covers the client half.
- Orderly handoff is the same as a crash for this purpose: the clear runs in detach after the stream has closed, and the field is not in handoff state.

**Reviewer: assessment of the proposal**

Sound and minimal. A `BeadsBoards::reconnected()` that clears `live_issues`, called in the welcome arm beside panels.reconnected(), makes the client mirror the server's post-disconnect state. A still-running agent loses its halo until it next reports, which is the documented "missing over false" preference. First welcome is a no-op.

Keep the scope to live_issues, optionally plus pending_flows. Clearing flow_requests would also drop a click made during the outage; today that request is merely dropped by the sink error path (main.rs:15008-15012), so neither choice matters much. Dropping the entry in on_session_exited is a reasonable belt-and-braces addition.

It is a behaviour change (a bug fix), fully unit-testable in flow_mode_tests, and needs a lat.md client note plus `lat check`.

## beads-terminalview-wiring-1: TerminalView owns 8 per-workspace Beads maps kept alive by 5 order-dependent per-frame sync passes

- **Lane:** maintainability (god type sub-state / focus-handle bookkeeping (lens 2))
- **Reviewer verdict:** Partially confirmed; value 3/5; effort M; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 4/5, confidence 4/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/main.rs:2462-2502 (visible_beads_boards .. ci_action_focus fields)`
- `crates/scribe-client/src/main.rs:14946-15017 (sync_beads_board_strips)`
- `crates/scribe-client/src/main.rs:15032-15059 (sync_lane_tab_focus)`
- `crates/scribe-client/src/main.rs:15064-15080 (sync_row_focus)`
- `crates/scribe-client/src/main.rs:15089-15159 (sync_flow_focus, poll_flow_node_focus, scroll_flow_focus_into_view)`
- `crates/scribe-client/src/main.rs:15418-15475 (sync_flow_node_controls, flow_band_for)`
- `crates/scribe-client/src/main.rs:15490-15603 (sync_strip_view, render_beads_boards)`
- `crates/scribe-client/src/main.rs:15613-15696 (sync_panel_view, board_geometry, render_beads_panels)`
- `crates/scribe-client/src/main.rs:16056-16060 (call order in render)`
- `crates/scribe-client/src/main.rs:17211-17263 (flow_node_control, flow_band_control)`

**Evidence**

Fields: visible_beads_boards, beads_strip_views, beads_panel_views, flow_node_controls, lane_tab_focus, flow_band_focus, flow_focused_node, row_focus. Each is keyed by WorkspaceId and pruned by its own `retain` against a different liveness set (visible boards, boards in Flow, open panels).
Five passes take the board mutex 6+ times per frame. render_beads_boards silently skips a board when sync_lane_tab_focus has not populated lane_tab_focus (`else { continue }` at 15545-15549). sync_flow_focus polls flow_node_controls that are only rebuilt later, inside render_beads_boards (15526).
flow_node_control and flow_band_control are free functions that touch only the two stores, yet live in the 25k-line binary.
Receipts: xray-main.rs.txt lists render_beads_boards at 20 commits and sync_beads_board_strips at 17, both in main.rs's top-churn functions. coupling.txt shows beads_board.rs <-> main.rs = 19 and beads_panel.rs <-> main.rs = 10. ce734448 fixed "focus handles were rebuilt on each repaint and so never held a place in the tab order". d1040e9e added +140 lines to main.rs for one pair of exit controls.

**Why it matters**

Adding one keyboard-focusable board control costs: a TerminalView field and initializer, a sync fn with its own retain rule, a call at the right place in `render`, a BeadsBoardRender field, a same_inputs line, and threading through RailFocus/BoardStores. That is about 7 edits across 2 files, 4 of them in the god file. Forgetting the retain leaks handles; mis-ordering the sync drops the board for a frame or loses Tab order, which is exactly ce734448.

**What the auditor ruled out**

The field comments (2473-2498) and lat.md/client.md:1525-1546 explain why handles must be cached across frames and polled (GPUI has no per-element focus callback). That justifies the cache, not five separate maps on TerminalView. Checked the ratchets: tools/check-reachability.sh:185-196 follows `mod x;` submodules and `scribe_client::` imports and only needs fn dispatch_server_message / server_message_variant to stay in main.rs. tools/check-parity-inventory.sh:524-526 reads only dispatch_server_message. Neither names a beads function. check-contract.py scans only beads_board.rs, beads_flow.rs and beads_board_a2.rs, so it is unaffected.

**Proposed change**

1. New lib module `scribe_client::beads_wiring` (add `pub mod` in lib.rs and import it from main.rs so the reachability ratchet sees it wired). It holds `pub struct BoardWiring { visible: Vec<(WorkspaceId, bool)>, per_workspace: HashMap<WorkspaceId, WorkspaceWiring> }` and `struct WorkspaceWiring { strip: Option<Entity<BoardStrip>>, panel: Option<Entity<PanelLayer>>, lane_tabs: (FocusHandle, FocusHandle), flow_band: Option<(FocusHandle, FocusHandle)>, rows: HashMap<String, FocusHandle>, flow_nodes: HashMap<String, FlowNodeControl>, flow_focused: Option<String> }`.
2. One `BoardWiring::sync(&mut self, visible, &mut BeadsBoards, &Window, &App)` replaces sync_lane_tab_focus, sync_row_focus, sync_flow_focus, poll_flow_node_focus and sync_flow_node_controls: one retain, one lock.
3. Move flow_node_control and flow_band_control into beads_flow.rs.
4. TerminalView keeps a single `beads: BoardWiring` field plus render_beads_boards / render_beads_panels, which still need self.shell for rects. Update the lat.md refs for the moved symbols (`lat check`).

**Pinned by**

beads_board.rs strip_cache_tests; beads_panel.rs panel_cache_tests; the main.rs test near 23437 that embeds the child the way render_beads_boards does (lat.md test "Root-synced child invalidation"); e2e tests/e2e/func/beads-board.sh (Tab+Enter node activation, keyboard move) and tests/e2e/visual/beads-board.sh. Add a headless test that a second frame with unchanged inputs returns identical FocusHandles for lane tabs, rows and flow nodes.

**Enables / depends on**

Removes about 8 fields and 12 methods from TerminalView. Easier after beads-store-workspace-state-1.

**Reviewer: what was re-checked**

Facts hold.
- The eight fields are at main.rs:2462-2498, each with its own retain: lane_tab_focus by visible (15034), row_focus by visible plus eligible ids (15072-15074), flow_band_focus by in-flow (15099), flow_node_controls by in-flow (15437), strip views (15529), panel views by open panels (15631).
- Call order is at main.rs:16056-16060, with sync_flow_node_controls run later inside render_beads_boards (15526). sync_flow_focus therefore polls the previous frame's controls: a one-frame lag that is harmless.
- The `else { continue }` on a missing lane_tab_focus entry is real (15545-15549), and unreachable while the order holds.
- flow_node_control and flow_band_control (17211-17263) touch only the two store Arcs.
- xray: render_beads_boards 20 commits, sync_beads_board_strips 17. coupling.txt: board<->main 19, panel<->main 10.
- ce734448 confirms the per-frame-handle bug class.

No ratchet names a beads function. The reachability script follows lib modules transitively (tools/check-reachability.sh:181-241).

What weakens it:
- All the receipts date from the August build-out. The beads files have had 1 commit since September, and main.rs beads functions are quiet. Exposure is low now.
- The claimed saving is overstated. A new focusable control still needs a BeadsBoardRender field, a same_inputs line, the render destructure and test-probe literals. Roughly 7 edits become 5.

**Reviewer: corrections**

- The call order is at main.rs:16056-16060, not 16056-16060 alone: the fifth pass runs inside render_beads_boards at 15526.
- visible_beads_boards is also read by board_cards and press_board_edge (main.rs:11958-11982), and flow_node_controls by flow_node_has_keyboard_focus (15811). The cluster is not fully disjoint from the rest of TerminalView.
- The "6+ locks per frame" are uncontended std mutex locks, a tidiness point rather than a cost.
- ci_action_focus and jump_button_focus (2500-2502) follow the same cached-handle pattern and are not covered by the proposal.

**Reviewer: assessment of the proposal**

Feasible, but with hidden coupling:
- BoardWiring::sync needs region rects for scroll_flow_focus_into_view (beads_board_rect uses self.shell and cx, 15145-15158), so it needs a rect callback or the scroll step stays in main.rs.
- sync_beads_board_strips must stay before sync_grid_geometry and publish_pane_sizes (16056-16066). The lane focus poll must run before render_beads_boards computes `rail`.
- The three liveness sets must be preserved as Option fields, e.g. flow handles dropped on leaving Flow so re-entry gets fresh ones as today.
- A new lib module adds a `module\t<name>\twired` line, so tools/reachability-baseline.txt must be updated. lat.md refs to TerminalView#sync_flow_focus, #flow_band_for, #sync_strip_view and #render_beads_boards (client.md:1530-1575, 2403-2407) need rewriting, then `lat check`.
- Tab order and focus retention are verified only by Docker e2e (func/beads-board.sh), not by cargo test.

Smaller step with most of the payoff: group the five focus maps (lane_tab_focus, flow_band_focus, flow_focused_node, row_focus, flow_node_controls) into one struct with a single sync and retain, kept in main.rs or a bin child module. Move flow_node_control and flow_band_control into beads_flow.rs. Leave the strip and panel entity caches and visible_beads_boards on TerminalView.

## beads-write-timeout-string-1: Client decides 'write may have saved' by substring-matching the server's free-text failure reason

- **Lane:** stability (error design / stringly-typed error across IPC (lens 5))
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 2/5, confidence 5/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- crates/scribe-client/src/beads_panel.rs:1562-1570 (finish_write_at, `reason.contains("timed out")`)
- `crates/scribe-client/src/beads_panel.rs:1571-1583 (generic Failed arm: 'nothing was saved')`
- `crates/scribe-client/src/beads_panel.rs:1617-1621 (force_convergence)`
- `crates/scribe-server/src/beads_board.rs:1021-1026 (format!("bd {operation} timed out"))`
- `crates/scribe-server/src/beads_board.rs:916 (operation = "issue write")`
- `crates/scribe-common/src/protocol.rs:569-573 (BeadsIssueWriteResult)`

**Evidence**

The server builds the reason with `format!("bd {operation} timed out")`. The client routes `BeadsIssueWriteResult::Failed { reason } if reason.contains("timed out")` to the indeterminate-outcome path (warning toast "The change may still have saved. Reloading to check." plus force_convergence, which re-reads the board and the issue). Every other Failed goes to an error toast saying nothing was saved, with no reconcile.
The two crates pin the wording separately (server test at beads_board.rs:2516 and 2576, client test at beads_panel.rs:4744). No shared constant or type links them.

**Why it matters**

Rewording the server message (for example to "timeout" or a localized or structured reason) keeps both crates' builds green, and their unit tests if each side is updated on its own. After that a timed-out `bd` write that actually landed is reported as "nothing was saved" and the panel is not reconciled. The user then retries a non-idempotent verb; AddComment is in the same write queue, which gives a duplicate comment. The inverse also holds: any bd stderr containing "timed out" (such as a lock wait) is reported as possibly saved.

**What the auditor ruled out**

Looked for a typed signal: BeadsIssueWriteResult has only Applied, PreconditionFailed and Failed{reason}. Checked that the client-side WRITE_DEADLINE (15s, beads_panel.rs:81, expire_writes_at 1591-1615) covers a lost reply. It does, but a delivered Failed reply removes the in-flight entry first, so the deadline never fires on this path. Not in specs/017. No lat.md statement that the wording is contractual.

**Proposed change**

No wire change. In scribe_common::protocol add `pub const BEADS_WRITE_TIMED_OUT: &str = "bd issue write timed out";` and `impl BeadsIssueWriteResult { pub fn outcome_unknown(&self) -> bool }`. The server's write path returns exactly that constant; the client arm becomes `result if result.outcome_unknown()`. Old and new peers keep interoperating because the string on the wire is unchanged. A typed `TimedOut` variant can follow later behind the existing beads_write capability.

**Pinned by**

Existing server test asserting the literal (beads_board.rs:2516, 2576) and client tests around beads_panel.rs:4744 and 4885; repoint both at the shared constant. Add one protocol.rs unit test for outcome_unknown().

**Reviewer: what was re-checked**

Re-read both sides.
- Client: beads_panel.rs:1562 is `Failed { reason } if reason.contains("timed out")`, which shows TIMEOUT_MESSAGE and calls force_convergence (1617-1621). Every other Failed (1571-1583) says nothing was saved and does not reconcile.
- Server: invoke_bd builds `format!("bd {operation} timed out")` (scribe-server/src/beads_board.rs:1025) with operation "issue write" (916).
- BeadsIssueWriteResult has only Applied, PreconditionFailed and Failed{reason} (protocol.rs:566-573).
- The literal is pinned separately: server tests at 2516 and 2576, client tests at beads_panel.rs:4744 and 4885.
- finish_write_at removes the in-flight entry and its deadline first (1532-1535), so the client-side WRITE_DEADLINE cannot rescue a misclassified reply.

No lat.md or spec text makes the wording contractual, and it is not in specs/017. The failure is latent: it needs a server rewording. Severity is a wrong toast plus a possible duplicate AddComment on retry.

**Reviewer: corrections**

- The substring match already catches a second, unrelated server string. The pre-write guard read goes fresh_issue_matches_guards -> run_bd (beads_board.rs:901), whose timeout text is "bd board query timed out" (1147), mapped to WriteError::Failed (312). So a guard-read timeout, where no write was attempted, is reported today as "may still have saved". That is harmless and conservative, but it means the proposed exact-constant match is not behaviour-preserving as claimed.
- The "any bd stderr containing 'timed out'" case is real, via "bd failed: {detail}" (920).

**Reviewer: assessment of the proposal**

Good direction, wrong predicate. To be strictly behaviour-preserving, the shared helper in scribe_common must keep substring semantics, e.g. `pub const BEADS_TIMED_OUT_MARKER: &str = "timed out"` and `BeadsIssueWriteResult::outcome_unknown()` using `contains`. The server's invoke_bd and run_bd timeouts should be built from the same marker, and both crates' tests repointed at it.

Switching to an exact match on "bd issue write timed out" would move the guard-read timeout and bd-stderr timeouts to "nothing was saved". That is arguably more accurate for the guard read but less safe for bd's own lock-wait timeouts. It is a deliberate behaviour decision, not a refactor.

No wire change and no ratchet impact; adding an inherent method to protocol.rs does not disturb the enum-variant regexes. A typed TimedOut variant behind beads_write remains the real fix later.

## beads-lane-index-u8-1: Lane is a raw u8 parallel to BeadsIssueQueue, with about 14 hand-written mapping tables and 3 duplicated pairs across board and panel

- **Lane:** maintainability (duplicated source of truth / raw ids instead of types (lenses 1, 3))
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/beads_board.rs:1480-1498 (card_drop_verb, card_drag_source)`
- `crates/scribe-client/src/beads_board.rs:1501-1522 (lane_index, queue_for_lane)`
- `crates/scribe-client/src/beads_board.rs:1532-1546 (state_snapshot, state_snapshot_mut)`
- `crates/scribe-client/src/beads_board.rs:1569-1616 (lane_cards_mut, lane_total_mut, move_snapshot_card)`
- `crates/scribe-client/src/beads_board.rs:1073-1088 (step_key_move arithmetic, .min(4))`
- `crates/scribe-client/src/beads_panel.rs:491-501 (LANE_NAMES, placement_reason)`
- `crates/scribe-client/src/beads_panel.rs:1436-1444 (guards from source_lane 1/2)`
- `crates/scribe-client/src/beads_panel.rs:1881-1914 (queue_lane, board_snapshot, snapshot_card)`
- `crates/scribe-client/src/beads_board_a2.rs:202-214 (LaneScroll::at_mut)`
- `crates/scribe-client/src/beads_board_a2.rs:533-546 (queue_items)`
- `crates/scribe-client/src/beads_board_a2.rs:583-591 (queue_name)`
- `crates/scribe-common/src/protocol.rs:416-435 (BeadsBoardSnapshot five parallel fields + totals)`

**Evidence**

31 `lane: u8` / `*_lane: u8` / `Option<u8>` parameters and fields across beads_board.rs and beads_panel.rs (CardDragState, CardKeyMove, OptimisticDrop, CardDragPaint, BeadsPanel.lane, panels.open, classifier_won).
Exact duplicates still present:
- queue_lane (panel:1881) == lane_index (board:1501).
- board_snapshot (panel:1891) == state_snapshot (board:1532), plus an inline third copy in update (board:672-676).
- LANE_NAMES (panel:491) repeats queue_name (a2:583).
Magic lane numbers: `source_lane > 2`, `1 if source_lane != 1`, `4 =>`, `.min(4)`, `match drag.source_lane { 1 => "open", 2 => "in_progress" }`.
Receipt: 1cc44be5 (2026-08-21) "unify the Beads board's duplicated control helpers" fixed this class once: "paint decided whether a target was accepted with an inline lane check while the guarded write decided the same question with a verb match, so the two could drift" and "the queue-label match existed in two files despite one of them documenting itself as the shared source". coupling.txt shows board <-> panel co-change = 10.

**Why it matters**

Any change to queue semantics (which lanes drag, which drop writes which verb, labels, a sixth queue) must be made in up to 14 match tables across three files. The u8 tables end in `_ => None` or a default (`_ => "Its status is closed."`), so the compiler cannot flag a missed one, whereas the queue-typed tables are exhaustive. The root cause is that BeadsBoardSnapshot exposes five parallel fields and no by-queue accessor, so each consumer wrote its own.

**What the auditor ruled out**

Read the lane_index doc (1498-1500): the u8 is described as "the five-lane order every drag, snapshot, and write path already speaks". That is a convention, with no wire or persistence reason; the u8 never crosses IPC (writes send BeadsIssueWrite verbs; lane pins persist as BeadsIssueQueue). check-contract.py's equal-track regex forbids `/ 5` in beads_board.rs but not a queue list. The all-25-pairs card_drop_verb test exists, so the matrix is pinned.

**Proposed change**

1. In scribe_common::protocol add inherent helpers only, with no field or serde change: `BeadsIssueQueue::ALL`, `BeadsBoardSnapshot::{items(q), items_mut(q), total_mut(q), find(id) -> Option<(BeadsIssueQueue, &BeadsBoardItem)>}`, `BeadsBoardState::{snapshot(), snapshot_mut()}`.
2. Delete lane_cards_mut, lane_total_mut, the snapshot_card array, state_snapshot, board_snapshot, queue_lane, queue_items and LANE_NAMES in favour of them.
3. Change the client's `u8` lane fields and params to `BeadsIssueQueue`. card_drop_verb(source, target) and the queue_card_drop guards become exhaustive matches on the enum. step_key_move walks `ALL`.
Do it in two commits (accessors first, then the type change) so each diff is reviewable.

**Pinned by**

beads_board.rs tests: the 25-pair drop-matrix test added by 1cc44be5, accepted_drop_moves_optimistically_until_its_generation_snapshot, failed_drop_reverts_to_its_source_lane, authoritative_classifier_lane_wins_with_a_notice_outcome, only_backlog_ready_and_in_progress_cards_can_lift. beads_panel.rs write-queue tests. protocol.rs msgpack round-trip tests guard that no wire shape changed.

**Enables / depends on**

Shrinks beads-store-workspace-state-1 (the Gesture enum carries queues). The server-side and mobile consumers of BeadsBoardSnapshot could reuse the accessors.

**Reviewer: what was re-checked**

Re-read the tables.
- beads_board.rs: card_drop_verb with magic 1/2/4 (1480-1492), card_drag_source (1494), lane_index and queue_for_lane (1501-1522), lane_cards_mut and lane_total_mut (1569-1589), move_snapshot_card `> 4` (1597), step_key_move `.min(4)` (1079).
- beads_panel.rs: LANE_NAMES and placement_reason with a `_ =>` default (491-501), guards from source_lane 1/2 (1438-1442), queue_lane (1881-1889), board_snapshot (1891-1897), snapshot_card (1899-1914).
- beads_board_a2.rs: LaneScroll::at_mut (204-212), queue_items (533-546), queue_name (583-591).

Exact duplicates confirmed: queue_lane == lane_index; board_snapshot == state_snapshot (beads_board.rs:1532-1538), with a third inline copy at 672-676; LANE_NAMES repeats queue_name's literals.

The u8 never crosses IPC or persistence. Lane pins persist as BeadsIssueQueue, and writes send BeadsIssueWrite. The only stated reason is the convention comment at 1498-1500. 1cc44be5's message documents the same drift class being fixed once already. BeadsBoardSnapshot's five parallel fields (protocol.rs:416-435) are the root cause.

Caveat on exposure: this code has had 1 commit since September, so the payoff is correctness-by-construction rather than frequent-edit savings.

**Reviewer: corrections**

- By grep there are about 29 production `lane*: u8` / `Option<u8>` / `-> u8` sites in beads_board.rs (including paint parameters at 2645, 2806, 2824, 3036, 3426, 3999) and about 9 in beads_panel.rs. That is more than the 31 quoted once paint code is included.
- panel_geometry takes an unused `_lane: u8` (beads_panel.rs:226).
- Tests use raw lane literals heavily (e.g. beads_board.rs:4398-4413, 4731-4732; beads_panel.rs:3833, 3875), so the type change carries wide mechanical test edits.

**Reviewer: assessment of the proposal**

Would work and is compiler-checked end to end. The 25-pair matrix test (beads_board.rs:4731-4732) and the drop, revert and classifier tests pin behaviour. Exhaustive matches replace the `_ => None`, `_ => "closed"` and `unwrap_or("another lane")` defaults, which are unreachable for valid lanes, so behaviour is unchanged.

Prefer keeping the accessors client-side, next to the existing pub(crate) queue_items and queue_name in beads_board_a2.rs, rather than widening scribe_common's public surface. The server builds the snapshot field by field and gains nothing; that also keeps protocol.rs out of the diff.

Order the work:
1. Delete the three exact duplicates (queue_lane, board_snapshot, LANE_NAMES) in favour of the existing functions. This is S and zero risk.
2. Then the u8 -> BeadsIssueQueue type change. This is M and touches paint signatures and many tests.

step_key_move needs an ordered `ALL` array, and LaneScroll field order must match it. check-contract.py's `/ 5` regex is unaffected.

## beads-two-store-paired-ops-1: One issue-write and board lifecycle is split across two separately locked stores, with every edge hand-paired at the call site

- **Lane:** maintainability (change amplification / context threading (lenses 1, 7))
- **Reviewer verdict:** Partially confirmed; value 2/5; effort M; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/main.rs:12225-12246 (release_board: take -> queue_card_drop -> apply_card_drop)`
- `crates/scribe-client/src/beads_board.rs:3723-3740 (apply_drop, second copy of the same pair)`
- `crates/scribe-client/src/beads_board.rs:3643-3651 (card click: panels.open + boards.request_card_flow)`
- `crates/scribe-client/src/main.rs:20041-20058 (BeadsBoard: panels.sync_board, boards.update, panels.classifier_won)`
- `crates/scribe-client/src/main.rs:20113-20119 (write result: boards.finish_card_drop + panels.finish_write)`
- `crates/scribe-client/src/main.rs:15171-15180 (send failure: boards.cancel_card_drop + panels.write_send_failed)`
- `crates/scribe-client/src/main.rs:8836-8843 (retire_project_board: panels.retain_regions vs boards.update(NotDetected))`
- `crates/scribe-client/src/main.rs:14954-14994 (per-frame retain + drain of both)`
- `crates/scribe-client/src/main.rs:17220-17229 (flow node: boards.move_flow_cursor + panels.navigate_to_issue)`
- `crates/scribe-client/src/main.rs:21254-21260 (welcome)`
- `crates/scribe-client/src/beads_board.rs:1956-1957 (hover_state + panel_state on BeadsBoardRender)`

**Evidence**

The optimistic half of a card write lives in BeadsBoards.optimistic_drops; its queue, in-flight and deadline half lives in BeadsPanels (pending_writes, in_flight_writes, write_deadlines). I counted 10 operations that must touch both stores, each written out at the call site as two or three separate critical sections. The drop pair exists twice (main.rs release_board and beads_board.rs apply_drop, whose own comment says it mirrors the other). retire_project_board already treats the two stores asymmetrically.
Both `Arc<Mutex<..>>` handles are threaded as a pair through Shared, ReaderCtx, BeadsBoardRender, BoardStores, CardContext and flow_node_control.
I checked all 27 + 29 lock sites in the two files plus the main.rs pairs: the locks are never nested, so there is no deadlock today. The cost is non-atomic pairs and duplication.
Receipt: 7aa82e1c fixed a self-deadlock on the board mutex; coupling.txt shows board <-> panel = 10 co-changes.

**Why it matters**

A new write-lifecycle edge (a new verb outcome, undo, cancel, reconnect) needs matching calls on both stores at every call site, on both the UI thread and the IPC reader thread, in the right order. Nothing enforces the pairing. The IPC thread can interleave between the halves (for example a snapshot arriving between queue_card_drop and apply_card_drop), which today is benign only because each case was reasoned through by hand.

**What the auditor ruled out**

Looked for a reason the stores must be separate: BeadsEditor holds only the panels handle (beads_panel.rs:855-872) and the panel paints by locking panels during render (2495, 2720, 3419, 3531). Those are consistent with a facade that still exposes each store. lat.md/client.md:2407 documents the non-reentrancy hazard, which argues against merging into one mutex, so I do not propose that. Checked for a lock-order inversion and found none.

**Proposed change**

Add `#[derive(Clone)] pub struct BeadsStores { pub boards: Arc<Mutex<BeadsBoards>>, pub panels: Arc<Mutex<BeadsPanels>> }` in beads_board.rs. Its methods hold the pairs, with a fixed panels-then-boards order and no nesting: `commit_card_drop(drag)`, `open_card(ws, card, lane)`, `apply_board_state(ws, state)`, `finish_write(ws, id, result)`, `write_send_failed(ws, id)`, `retain_regions(live)`, `retire_project(ws, remaining)`, `reconnected(caps)`, `activate_flow_node(ws, id)`. Replace the two-handle pairs in Shared, ReaderCtx, BeadsBoardRender, BoardStores and CardContext with one `BeadsStores`. release_board and row_key_handler both call commit_card_drop; delete apply_drop.

**Pinned by**

Existing store-level tests in both files (drop, finish, cancel, classifier, sync_board); e2e func/beads-board.sh drag and keyboard-move cases. Add one test that commit_card_drop from the keyboard path and the pointer path produce identical (pending_writes, optimistic_drops) state.

**Enables / depends on**

Gives beads-live-issues-reconnect-1 and beads-store-workspace-state-1 one home for reconnect and forget-workspace.

**Reviewer: what was re-checked**

The paired call sites are real. I re-read:
- release_board (main.rs:12225-12246);
- apply_drop (beads_board.rs:3723-3740), whose own doc says it mirrors release_board;
- card click (3643-3651);
- the BeadsBoard arm (main.rs:20041-20058), three critical sections;
- the write result arm (20113-20119);
- send failure (15171-15180);
- retire_project_board (8836-8843);
- per-frame drain (14954-14994);
- flow_node_control (17220-17229);
- welcome (21254-21260).

Locks are never nested at any of these sites, so there is no deadlock today. lat.md/client.md:2407 and 7aa82e1c document why one merged mutex is unwanted.

The case is weaker than presented:
- Only one pair is duplicated (the drop pair). The other nine are single call sites.
- The stated mechanism, the IPC thread interleaving between the halves, is not fixed by the proposal. The facade keeps two separate critical sections.
- With `pub boards` and `pub panels` the facade enforces nothing.
- The retire_project_board asymmetry is deliberate ("Retire the old issue IDs and queued edits before requesting an unambiguous copy", 8834-8835).
- All receipts are from August; board<->panel co-change of 10 is build-out, and the area is quiet since September.

Nine one-caller wrapper methods are a pass-through layer, which is rubric lens 7 pointing the other way.

**Reviewer: corrections**

- I count 19 `.lock()` sites in production beads_board.rs and 19 in production beads_panel.rs, not 27 and 29. The auditor's figures probably include tests.
- 7aa82e1c was a re-lock of the board mutex during paint, unrelated to pairing across the two stores.
- The "10 operations" count is accurate, but 9 of them occur exactly once.

**Reviewer: assessment of the proposal**

Mechanically feasible. It needs these fixed orders kept:
- BeadsBoard arm: panels.sync_board, then boards.update, then panels.classifier_won.
- Write result arm: boards.finish_card_drop, then panels.finish_write.
- Drop: panels.queue_card_drop gates boards.apply_card_drop.

It also churns BeadsBoardRender (and therefore same_inputs, the render destructure and the test probes at beads_board.rs:6142-6160), BoardStores, CardContext, Shared and ReaderCtx, for little gain.

The dispatch arms stay in dispatch_server_message, so the reachability and parity ratchets are unaffected.

Smaller change with most of the payoff: make apply_drop pub(crate) or pub and call it from release_board (S, removes the only real duplicate). Add the reconnect hook from beads-live-issues-reconnect-1. Leave the rest. No cargo test covers release_board or the reader arms, only Docker e2e, so the full facade is not validated by compiler plus unit tests.

## beads-view-cache-diff-1: Cached board and panel views depend on a hand-listed same_inputs and on paint-time store reads the diff cannot see; the documented 'paint runs inside the guard' rule is stale

- **Lane:** maintainability (invariant in convention / cache key drift (lens 3))
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/beads_board.rs:1947-2011 (BeadsBoardRender, 17 fields)`
- `crates/scribe-client/src/beads_board.rs:2047-2088 (BoardStrip::same_inputs, same_flow_band)`
- `crates/scribe-client/src/beads_board.rs:2219-2242 (render destructures exhaustively)`
- `crates/scribe-client/src/beads_panel.rs:1966-2000 (PanelLayerInputs, same_inputs)`
- `crates/scribe-client/src/beads_panel.rs:2492-2496 (pick_row read during paint)`
- `crates/scribe-client/src/beads_panel.rs:2718-2722 (pick_row read during paint)`
- `crates/scribe-client/src/beads_panel.rs:3418-3419 (comment_expanded read during paint)`
- `crates/scribe-client/src/beads_panel.rs:3531 (can_write read during paint)`
- `crates/scribe-client/src/main.rs:15490-15518 (sync_strip_view drops the guard before the view renders)`
- `crates/scribe-client/src/main.rs:15586-15589 (comment: strip cannot take the lock)`
- `crates/scribe-client/src/beads_board.rs:374-380 (flow_snapshot doc)`

**Evidence**

`same_inputs` lists 15 of BeadsBoardRender's 17 fields by hand with `&&`. `render` destructures the struct without `..`, so a new field forces a paint decision but not a diff decision. PanelLayer::same_inputs lists 10 of 12 fields.
The panel paint also reads four values straight from the locked store that are in no diffed input: pick_row (twice), comment_expanded and can_write. They repaint correctly only because every mutation path also calls window.refresh() or happens to change another diffed input.
Since e42757ef (view caching), `render()` is called only from BoardStrip::render (beads_board.rs:2108), after sync_strip_view has dropped the guard (main.rs:15504, 15514). The repeated justification "the strip paints inside the guard and cannot retake a non-reentrant lock" (beads_board.rs:1970-1973, 2004-2009, 374-380; main.rs:15586-15588; lat.md/client.md:2407) no longer describes the code. The real reason for copying state into wiring is now the cache diff.
Receipts: 9cff8914 (hover mutated state with no frame requested), dfb12104 and dd0e4228 (cached strip placement), and the scribe-sa1d write-up in lat.md/client.md:1548-1571 are all in this invalidation seam.

**Why it matters**

Adding a paint input to BeadsBoardRender or PanelLayerInputs without adding it to same_inputs compiles and passes the unit tests, which drive the stores rather than the cache. The strip then replays a stale subtree until an unrelated repaint, as in the scribe-sa1d symptom. Adding a store mutation path that does not refresh leaves pick-row, comment-expansion or write-gate paint stale for the same reason. The stale doc points maintainers at the wrong invariant.

**What the auditor ruled out**

lat.md/client.md:1525-1590 documents the two invalidation edges and the deliberate exclusion of the live editor and store handles. I am not proposing to change that design, only to make the diff exhaustive. Tried to find a reachable stale-paint path for pick_rows: update, sync_board, open and set_write_enabled each also change a diffed input (panel, notice, write_enabled), so there is no live bug today. The exclusion of flow_band in lanes mode (2076-2088) is intentional and must be kept.

**Proposed change**

1. Rewrite both same_inputs to destructure `self.wiring` and the candidate exhaustively (`let BeadsBoardRender { rect, overlay, hover_state: _, panel_state: _, .. every field named .. } = ..`), so a new field is a compile error until it is compared or explicitly ignored.
2. Add `pick_row: Option<PanelPickRow>`, `expanded_comments: BTreeSet<usize>` (for the open issue) and `can_write: bool` to PanelLayerInputs, filled in render_beads_panels under the lock it already takes (main.rs:15643-15660). Remove the four paint-time locks so panel paint is a pure function of diffed inputs, as board paint already is.
3. Correct the stale guard comments and lat.md/client.md:2407 to state the real rule: paint reads only diffed inputs.

**Pinned by**

beads_board.rs strip_cache_tests and beads_panel.rs panel_cache_tests (lat.md test "Root-synced child invalidation"). Add panel_cache_tests cases: toggling a pick row and toggling a comment each flip same_inputs to false.

**Enables / depends on**

Makes beads-terminalview-wiring-1 safer; new handles cannot be forgotten in the diff.

**Reviewer: what was re-checked**

Re-read the diff code.
- BeadsBoardRender has 17 fields (beads_board.rs:1947-2011). same_inputs compares 15 by hand (2047-2073), with hover_state and panel_state excluded and flow_band gated by same_flow_band (2084-2088). render destructures without `..` (2224-2242), so a new field forces a paint decision but not a diff decision.
- PanelLayerInputs has 12 fields and same_inputs lists 10 (beads_panel.rs:1966-2000).
- Panel paint reads the store directly: pick_row at 2491-2495 and 2717-2721, comment_expanded at 3418-3419, can_write at 3531. None is in the diff.

The guard comments are stale. `render` is called only from BoardStrip::render (2108) and a test probe (6135). sync_strip_view drops the guard before returning or updating (main.rs:15498-15517), and the child renders after the root's render returns via mount_synced_view (16020-16026). Yet beads_board.rs:1972-1973, 2007-2009 and 376-380, main.rs:15586-15588 and lat.md/client.md:2407 still say the strip paints inside the guard.

lat.md/client.md:1525-1590 documents the two-edge design and the deliberate exclusions; the proposal keeps that design.

I also found a narrow path the auditor ruled out. BeadsPanels::update removes pick_rows (beads_panel.rs:1274, 1289) on the IPC thread. If the re-read detail equals the stored one, e.g. the reconcile re-read after a write timeout that did not land, `panel` and `notice` compare equal. No diffed input changes and no refresh is requested, so an expanded pick row stays painted until the next unrelated repaint. It is cosmetic and I did not exercise it in a running client.

**Reviewer: corrections**

- The auditor's claim that update/sync_board/open/set_write_enabled "each also change a diffed input" is not strictly true for update() with an identical detail, as above.
- can_write is fully derivable from two inputs already diffed, write_enabled and panel.detail.status (beads_panel.rs:1396-1401), so it needs no new input field.
- lat.md/client.md:2407 says render_beads_boards "holds the board guard across the whole render pass". The guard is per loop iteration and dropped inside sync_strip_view.

**Reviewer: assessment of the proposal**

Step 1 (exhaustive destructure of both sides in both same_inputs, with explicit `_` for the excluded handles and the flow_band special case kept) is a pure compile-time guard. It is behaviour-preserving, S, and fully validated by the compiler plus strip_cache_tests and panel_cache_tests.

Step 2 is sound but is paint-path plumbing. Add pick_row and the open issue's expanded-comment indices to PanelLayerInputs under the lock render_beads_panels already takes (main.rs:15643-15660). Compute can_write from existing inputs. Click handlers still need the `state` Arc, so only the read locks go away. It closes the stale pick-row path, so it is a small behaviour fix, and paint correctness is only visually verifiable.

Step 3 edits lat.md and needs `lat check`. The reworded rule should be "paint reads only diffed inputs", because a paint-time store read would no longer deadlock but would bypass the cache diff.

Step 1 plus step 3 alone are safely automatable; step 2 is not.

## beads-contract-mirror-1: A2/A3 contract is generated to JSON but hand-mirrored three times in Rust; typography and 18 geometry keys have no Rust owner, and two docs about the gate are stale

- **Lane:** maintainability (generated-vs-handwritten drift / duplicated source of truth (lens 1))
- **Reviewer verdict:** Partially confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 2/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/beads_board_a2.rs:32-124 (66 mirrored consts)`
- `crates/scribe-client/src/beads_board_a2.rs:130-135 (PINNED_LANE_SHARE comment)`
- `crates/scribe-client/src/beads_board_a2.rs:1655-1831 (manifest test: Deserialize mirror + 66 asserts)`
- `crates/scribe-client/src/beads_board.rs:1904-1912 (TAB_CUE_* 'not part of the generated contract')`
- `.impeccable/mocks/check-contract.py:29-31 (fixed Rust source paths)`
- `.impeccable/mocks/check-contract.py:206-253 (check_drift regexes)`
- `.impeccable/mocks/check-contract.py:325-333 (hard-coded 0.85, 1552, row_capacity)`
- `.impeccable/mocks/gen-contract.py:501 (emits pinned_lane_share)`
- `AGENTS.md:39-41 and CLAUDE.md (says contract check is 'not in ready/CI')`
- `justfile:65-72 (ready runs beads-board-contract)`
- `.github/workflows/quality.yml:59-60`
- `.pre-commit-config.yaml:40-44`

**Evidence**

Chain for one geometry value: mock CSS -> gen-contract.py extraction -> committed a2a3-contract.json -> Rust `pub const` (by hand) -> field in the test's Deserialize struct (by hand) -> assert_matches line (by hand) -> import list (by hand).
I compared the manifest to the test: 6 of 49 a2 keys and 12 of 35 a3 keys are asserted nowhere in Rust, including pinned_lane_share = 0.85. The comment at a2:130-135 (repeated at board:1907) says that value is "not part of the generated machine contract", but gen-contract.py has emitted it since 2d014c86. check-contract.py pins it to a literal 0.85 instead, so three unlinked copies exist.
The manifest's whole `typography` block (font sizes 9, 9.5, 11, 12, 17) has no Rust consumer; beads_board.rs paints with 17 raw `metrics.at(<literal>)` calls (6x 9.5, 6x 12.0, ...).
check_drift ties its ratchets to three fixed file paths and source regexes (for example no `/ 5` anywhere in beads_board.rs, tests included).
AGENTS.md and CLAUDE.md say the contract check is not in ready/CI, yet justfile:69, quality.yml:60 and the pre-commit hook all run it (since 9d0bf700).
Receipt: bc92961f found "paint code still restated 21 of its values as Rust literals ... regenerating after a mock change would leave these literals stale while every gate stayed green".

**Why it matters**

A mock change to typography or to an unasserted key regenerates the JSON and passes every gate while Rust paints the old value. That is the gap bc92961f closed for geometry and left open for type. Adding one contract value costs five hand edits. Splitting beads_board.rs (as other findings and its 7k lines invite) silently takes moved paint code out of check_drift and out of the pre-commit `files:` trigger.

**What the auditor ruled out**

The a2 module doc (19-24) and lat.md/test.md describe the mirror-and-assert design as deliberate, and it does stop drift for the 66 mirrored values. The gap is coverage and edit count, not the idea. TAB_CUE_* is genuinely absent from the manifest (the comment is correct there). Ran the equal-track regex against the comment-stripped source: 0 hits today and no history of misfires, so the brittleness is latent. Confirmed check-contract.py already regenerates and diffs the manifest, so a generated .rs can reuse that staleness check.

**Proposed change**

1. Small, now: fix the two stale PINNED_LANE_SHARE comments and assert it against `a2.pinned_lane_share` in constants_match_the_generated_contract. Correct AGENTS.md / CLAUDE.md to say the check is in ready, pre-commit and CI.
2. Have gen-contract.py also write `crates/scribe-client/src/beads_contract_generated.rs` (committed, `// @generated`, `pub const` per numeric geometry key and per typography role size). Extend check-contract.py's existing fresh-vs-committed comparison to that file. beads_board_a2.rs re-exports the names it uses. Delete the Deserialize mirror and the 66 assert lines; keep the visible_row_count calibration assert. Replace the 17 `metrics.at(<literal>)` font sizes with the generated typography consts.
3. In check-contract.py, derive the scanned Rust files from a glob `crates/scribe-client/src/beads_*.rs` (same glob in the pre-commit `files:`), so a future file split stays covered.

**Pinned by**

constants_match_the_generated_contract proves today's values equal the manifest, so the generated consts are identical. tests/e2e/visual/beads-board.sh (screenshot contract) and `just beads-board-contract` in ready/CI.

**Enables / depends on**

Prerequisite for safely splitting beads_board.rs into store and paint files.

**Reviewer: what was re-checked**

Confirmed parts:
- beads_board_a2.rs:32-124 holds 65 mirrored consts. The module doc (19-24) and the manifest test (1655-1831) are the deliberate mirror-and-assert design.
- The PINNED_LANE_SHARE comment is stale. beads_board_a2.rs:130-135 and beads_board.rs:1906-1909 say it is not in the generated contract, but gen-contract.py:501 emits it, a2a3-contract.json:64 carries 0.85, and check-contract.py:332 pins a literal 0.85. The Rust const is asserted against nothing.
- I recomputed the unmirrored keys from the test's Deserialize structs: 6 of 49 a2 and 12 of 35 a3, matching the auditor.
- beads_board.rs has 17 `metrics.at(<literal>)` calls, and no Rust source references the manifest's typography block.
- AGENTS.md:39-41 (CLAUDE.md is a symlink to it) says the contract check is "not in ready/CI". justfile:69, quality.yml:59-60 and .pre-commit-config.yaml:40-44 all run check-contract.py.

Weakened parts:
- Most of the 18 unmirrored keys are not paint inputs. They are derived (a2 body_h), non-numeric (sub_columns, lane_epic_margin_left 'auto', qcount_margin_left '0'), mock-only (viewport_w, row_capacity), or a3 duplicates of asserted a2 values (strip_h, floor_h, floor_grip_*). The numeric values Rust genuinely restates without an assert are about five: pinned_lane_share, tab_spine_line_h, a3 band_pad_right, gap, progress_h.
- The contract is stable. a2a3-contract.json has 3 commits ever, the last on 2026-08-21. check-contract.py is untouched since August, and beads_board_a2.rs has 1 commit since. "Five hand edits per contract value" is a cost that is not being paid.

**Reviewer: corrections**

- The mirrored const count in lines 32-124 is 65, not 66.
- "18 geometry keys have no Rust owner" overstates it: about 5 are real numeric paint values, and the rest are derived, non-numeric, mock-only or duplicates.
- The check_drift `/ 5` regex runs on comment-stripped beads_board.rs (check-contract.py:200-203, 247) and still scans test code. It has never misfired.
- AGENTS.md's parenthesis may have meant the -gen recipe, but as written it is wrong for `just beads-board-contract`.

**Reviewer: assessment of the proposal**

Step 1 is worth doing now and is safe. Fix the two stale comments. Add pinned_lane_share to the test's A2Geometry struct and assert the const against it; optionally do the same for the other four numeric values. Correct AGENTS.md (CLAUDE.md follows via the symlink).

Step 2 (gen-contract.py emits a committed .rs) replaces a working, documented gate on files nobody has touched in four months. It has hidden costs:
- The generated file must be rustfmt-stable, because `just ready` runs the contract check and then a mutating `cargo fmt`, and pre-commit runs fmt --check.
- A new lib module changes check-reachability output and needs tools/reachability-baseline.txt updated.
- The per-const doc comments carrying A2-G ids would move or be lost.
- lat.md/test.md and the a2 module doc describe the current design and need rewriting.
- Wiring typography into paint touches 17 call sites whose scaling semantics (metrics.at) are visual and e2e-only.

Defer step 2 until the mock or the file layout actually changes. Step 3 (glob the scanned files in check-contract.py and the pre-commit `files:` pattern) is cheap insurance, but only matters if beads_board.rs is split. Only step 1 is safely automatable.

## Examined and found sound

- Clone-report blocks for beads_board/beads_panel/beads_flow (dups.txt lines 4, 11-13, 18-23): all five are the same test-only ChromeColors literal inside #[cfg(test)] modules (beads_board.rs:4175, 6806; beads_panel.rs:3885, 5781; beads_flow.rs:2379), so the [PP] tag is wrong. ChromeColors has had no field change since July, so a shared fixture has near-zero value.
- What 'a2' means: beads_board_a2.rs is the model for the mock's normative direction 'A2 · Ledger + rail' (A3 = Flow). It is not a v2 or a leftover; check-contract.py keeps the retired 'Current' and 'A · Ledger' sections out of production.
- Lock ordering between the boards and panels mutexes: I checked every lock site in beads_board.rs (27) and beads_panel.rs (29) plus the paired sites in main.rs. The two guards are never held together, so there is no inversion to deadlock on.
- Mutex poison handling (`if let Ok(..) = lock()` at about 70 sites): production panics are denied by clippy, and card_drag_owns_pointer (main.rs:6099) deliberately fails closed. Low likelihood, documented intent.
- Two invalidation edges (window.refresh() at event time vs the root's same_inputs diff with mount_synced_view): a deliberate, documented design after scribe-sa1d (lat.md/client.md:1525-1571). Not proposing to replace it.
- Window-global gesture slots (resize, card_press, card_drag) being singletons rather than per-workspace: correct, since there is one pointer per window. Only their encoding as separate Options is covered, in beads-store-workspace-state-1.
- Optimistic drop reverting on any later snapshot (BeadsBoards::update 678-695): pinned by fence_stale_snapshot_reverts_an_applied_overlay, and the server fences stale refreshes by generation (scribe-server beads_board.rs apply_refresh_if_current). Intentional.
- beads_board_a2.rs layout model: GPUI-free, takes lane state as input, unit-tested (rail widths, windowing, row counts). Healthy.
- beads_flow.rs: pure layout (typed FlowLayoutError), presentation and paint are separate stages. The frozen-graph and fence rules live in BeadsBoards with tests. 16 commits / 4 fixes, none recurring.
- ci_bar.rs: clean store / model / layout / paint split keyed by repo root; retire() covers the lost-Cleared case after server replacement; 8 commits. ci_action_focus follows the same focus-cache pattern but is a single map with a single prune.
- check-contract.py's equal-track and raised-card regex ratchets: brittle text checks, but 0 current hits and no misfire in history. Only their fixed file paths matter (noted in beads-contract-mirror-1).
- Ratchet impact of moving wiring out of main.rs: check-reachability.sh follows `mod x;` and `scribe_client::` imports and needs only dispatch_server_message / server_message_variant in main.rs; check-parity-inventory.sh reads only dispatch_server_message. Neither names a beads function.

## Not covered

- beads_panel.rs paint half (about lines 2030-3740): only scanned for lock sites and paint-time store reads.
- BeadsEditor / EntityInputHandler (beads_panel.rs 590-1176): not reviewed.
- Inline test modules (about 7.7k lines across the five files): only sampled, to confirm what pins behaviour.
- gen-contract.py extraction internals (lines 126-560), check-flow.py and gen-flow.py: outlined or not read.
- beads_flow.rs layout algorithm: correctness not verified.
- The E2E scripts and oracles (tests/e2e/**/beads-board*): not read.
- Server-side beads_board.rs and ipc_server.rs: read only where a client finding needed the other half (focused-issue clearing, timeout string).
- Whether an orderly handoff lets the old server's final IssueFocused clear reach the client: not established.
- Nothing was built or run, per the rubric. The .beads ledger contains no exported issue database in this checkout, so 'already tracked' could not be checked beyond grep (no hits).
