# Audit findings: client-view-render-input

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

crates/scribe-client/src/main.rs 8600-16480 is one stretch of `impl TerminalView` (~300 fns) plus free helpers. Clusters by owned state:
(1) Pane reconcile 8591-8915: settles reader-owned `shared.tabs/active_session/workspaces` against GPUI-owned `PaneShell`; sends IPC (close/move/resize/tree report). Runs only from render().
(2) Pane paint 8917-9480: render_panes, compose_pane_content, bridges; mutates per-frame caches (pane_bounds, ai_borders, pane_content_views, link_feedback).
(3) Drag 9496-11390 (75 fns, ~17 view fields): workspace-pill drag (lib `WorkspaceDrag` state machine + main.rs glue, cross-window X11 probing, tear-out) and tab-subtree drag (`TabSubtreeDragState`, guest previews, settle motion). In-bar reorder state lives separately in `TitlebarView.drag` and `region_chrome.drag`.
(4) Lower region tab bars 11397-11860: a second tab-strip renderer beside lib `titlebar.rs`, sharing atoms and `PaintedTabs`.
(5) Grid pointer path 11916-12500: press/move/release priority chains over manual hit tests; gesture owner spread over `PointerState`, `scrollbars.drag`, `shared.beads_boards`.
(6) Overlays and keys 12516-14095, 15810-15998: palette/find/dialog/remote picker/share/vi/beads editor; keyboard owner chosen by router order in handle_root_key_down -> handle_modal_or_editor_key -> handle_overlay_key -> handle_vi_key -> handle_binding -> on_key_down, plus a capture listener, on_key_up, commit_ime_text and ensure_focus.
(7) Status/prompt/CI/Beads sync+render 14466-15700: per-frame sync_* steps that also drain outboxes.
(8) `impl Render` 16028-16126: ~26 mutating sync calls, then element assembly.
Three pumps drive state: drive_redraws closure, poll_window_lifecycle tick, and render().

## key-owner-router-1: Keyboard owner is re-derived by hand at 7 sites; key-up and IME paths have already fallen out of step (find/dialog/vi leak to the PTY)

- **Lane:** maintainability (3 invariants by convention / 1 change amplification (input routing precedence))
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 4/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/main.rs:15924-15935 (attach_root_interactions capture_key_down)`
- `crates/scribe-client/src/main.rs:15872-15906 (handle_root_key_down)`
- `crates/scribe-client/src/main.rs:13585-13601 (handle_modal_or_editor_key)`
- `crates/scribe-client/src/main.rs:13624-13717 (handle_overlay_key)`
- `crates/scribe-client/src/main.rs:13913-13930 (on_key_up)`
- `crates/scribe-client/src/main.rs:3568-3594 (commit_ime_text)`
- `crates/scribe-client/src/main.rs:15818-15836 (ensure_focus)`
- `crates/scribe-client/src/main.rs:3603-3622 (sync_ime: IME handler bound to focus.root)`
- `crates/scribe-client/src/x11_focus.rs:243-265 (should_suppress_key)`

**Evidence**

There is no value that says who owns the keyboard. About 17 owners (reconnect overlay, compositor overlay, drag-cancel, disconnect dialog, displaced window, share prompt, remote picker, beads editor, palette, lane drawer/flow/panel Escape, dialog, find, tab traversal, vi mode, bindings, share viewer, PTY) are ordered by statement position, and each of the 7 sites above carries its own partial predicate list. Coverage, from reading each site:
- find_overlay is known only to handle_overlay_key. on_key_up (gates: remote_connect, remote_recovering, window_displaced, disconnect_dialog, command_palette) and commit_ime_text (same five) do not know it.
- dialog, vi mode, share prompt and the beads editor are likewise absent from on_key_up.
Consequences read from the code (not executed):
(a) IME commit with find open goes to the shell. sync_ime registers the input handler on focus.root; open find keeps root focused (documented convention); GPUI window.rs:4442 only registers the handler when that handle is focused; commit_ime_text has no find branch and falls through to send_key_bytes. A CJK user composing a search term types it into the PTY.
(b) Under Kitty report-event-types, every press consumed by find, a dialog, vi mode, the beads editor or a bound chord still emits its release (`CSI ..;1:3u`) to the PTY. The only paired-release tracking is the one-off `swallowed_suspend_z` flag added by eb74e7df.
(c) In handle_overlay_key the four Escape steps (13655-13680) precede the dialog check (13703) and find check (13711), so Escape with a modal dialog up and a Beads panel open dismisses the panel behind the modal first.
(d) compositor_overlay_active runs in both capture (15926) and bubble (15884): two synchronous X11 get_property round trips per key-down on X11.
Receipts: on_key_up's gate list grew in three separate commits (eb74e7df, b86d60b1, 27162b8c); b86d60b1 had to add the same remote-picker/palette/disconnect predicates at 6 sites in one commit, 27162b8c at 5. Related fix commits: fe337c3f (restore modal keyboard routing), b770c07c, c652bcff, 910cb4b8, 35847433, 22739eda. Two docs/solutions entries exist for this area (keyboard-owner-by-router-precedence, focus-allowlist-revokes-new-overlay-controls).

**Why it matters**

Adding or changing a keyboard-owning surface requires remembering up to 7 independent predicate lists (key-down capture, modal pre-pass, overlay chain, key-up, IME commit, focus repair, share gate). A missed site compiles, passes existing tests (they exercise key-down), and leaks input to the PTY only under an IME or a Kitty-negotiating application, so it stays invisible. The precedence between owners can only be read by tracing early-returns across four functions.

**What the auditor ruled out**

Read docs/solutions/conventions/keyboard-owner-by-router-precedence-not-gpui-focus.md: router precedence instead of GPUI focus is deliberate, and this finding keeps it. lat.md/client.md:3439 and lat.md/test.md:6023 document that 'key releases bypass every press-only router' as intent, so (b) is a consequence of a documented choice, but the Ctrl+Z work (test handle_root_key_down_ctrl_z_press_repeat_and_release asserts 'paired release leaked') shows unpaired releases are treated as a defect when noticed. Checked that DialogView has no own key handler (dialog.rs has only track_focus/mouse stops), so (c) is not intercepted earlier. Checked the palette: ensure_focus moves focus to the palette handle, so its commit_ime_text branch is mostly unreachable rather than a counter-example. specs/017 does not mention IME or key release. The Beads ledger is a Dolt DB not present in the checkout, so I could not determine whether any of (a)-(c) is tracked.

**Proposed change**

Add a bin child module `key_router.rs` (same pattern as `mod project_tabs;`; the reachability script follows `^mod (\w+);` and only needs dispatch_server_message, server_message_variant and handle_layout_action to stay in main.rs). In it: `enum KeyboardOwner { Reconnect, CompositorOverlay, DisconnectDialog, Displaced, SharePrompt, RemotePicker, BeadsEditor, Palette, Dialog, Find, Vi, Terminal }` and `fn keyboard_owner(&self, window, cx) -> KeyboardOwner` holding the precedence once. Steps: (1) characterization table test owner x {key-down, key-up, IME commit} asserting no ClientMessage::KeyInput for non-Terminal owners; it will fail today for Find/Dialog/Vi key-up and Find IME, which forces an explicit decision. (2) Use the owner in on_key_up and commit_ime_text (`Find => overlay.push_str`, `Palette => push_str`, `RemotePicker => append_manual`, `Terminal => send`, else drop) and replace `swallowed_suspend_z` with a small `consumed_presses` set so a release is forwarded only if its press was. (3) Rewrite handle_modal_or_editor_key + handle_overlay_key + the capture listener as one `match owner`, evaluating the compositor guard once. (4) ensure_focus takes its modal handle from the owner. Update lat.md symbol refs for moved fns (`lat check`).

**Pinned by**

Existing: handle_root_key_down_ctrl_z_press_repeat_and_release, handle_root_key_down_ctrl_z_preserves_native_boundaries_and_owners, key_releases_use_only_generic_event_encoding, focused_beads_editor_receives_text_without_leaking_keys_to_the_pty, focused_terminal_keeps_tab_for_the_pty, chrome_focus_keeps_tab_traversal, unclaimed_control_survives_focus_repair_render, the translate_overlay_chord cases in keybindings. Needed: the owner x event table test in step 1. Step 3 alone is behavior-preserving except the Escape-vs-dialog order.

**Enables / depends on**

Makes new overlays (and the planned text-field work on palette/find) a one-arm change; removes the need for per-key release flags.

**Reviewer: what was re-checked**

Re-read every cited site in crates/scribe-client/src/main.rs. on_key_up (13913-13930) gates on exactly remote_connect / remote_recovering / window_displaced / disconnect_dialog / command_palette; commit_ime_text (3568-3593) knows the same five and nothing else. find_overlay is consulted for key routing only in handle_overlay_key (13682, 13711). (a) holds by reading: sync_ime hands focus.root to ImePaint (3616-3621), terminal_element.rs:1180 calls window.handle_input with it, GPUI window.rs:4442 registers the handler only when that handle is focused, the find overlay keeps root focused (docs/solutions/conventions/keyboard-owner-by-router-precedence-not-gpui-focus.md), and commit_ime_text falls through to send_key_bytes at 3591. Plain typing is unaffected because handle_root_key_down stops propagation; only real IME commits leak. (c) holds: the four Escape steps at 13655-13680 run before the dialog check at 13703. (d) holds: compositor_overlay_active is called at 15926 (capture) and 15884 (bubble), and should_suppress_key does a synchronous get_property().reply() (x11_focus.rs:243-265). Commits eb74e7df, b86d60b1, 27162b8c exist and each added predicates to on_key_up / commit_ime_text / the modal pre-pass. Not found in specs/017 or specs/022; the .beads checkout holds only status-change events, so tracking could not be determined. Nothing was executed.

**Reviewer: corrections**

The title overstates the leak set. For IME, only owners that leave focus on the root leak: find, vi mode, and the share prompt. `dialog`, the palette and the Beads editor move focus off the root (ensure_focus 15818-15830), so no input handler is registered and there is no IME leak there; the palette branch in commit_ime_text is effectively unreachable. (b) is documented intent, not an oversight: lat.md/client.md:3476 says 'Root key-up handling does not run overlays, bindings, share claims', and the lat test anchor is 'Key releases bypass the press router'. It leaks only to applications that negotiated Kitty report-event-types, which already handle releases, so severity is low. (d) is two local X round trips per key, negligible. '7 sites' is a fair count; b86d60b1 touched about 5-6 of them.

**Reviewer: assessment of the proposal**

The single `KeyboardOwner` enum does not fit the key-down chain as written. Several steps are try-and-decline claimants, not owners: run_share_key returns bool (13640), the Escape steps claim only if a side effect succeeded, claim_shell_chord depends on overlay_free, and handle_vi_key (13523-13548) declines modified keys and bound chords. 'Vi' cannot be a total owner. Step 3 (one `match owner` across capture and bubble) is not behavior-preserving: the capture-phase branch exists so the palette and remote picker beat focused chrome controls, and the Beads editor is decided by GPUI focus. That chain has 9 fix commits; rewriting it is the risky part. Smaller change with most of the payoff: one `fn modal_text_owner(&self) -> Option<ModalOwner>` (total owners only: disconnect dialog, displaced, recovering, remote picker, palette, dialog, find) used by on_key_up and commit_ime_text, plus `Find => overlay.push_str`. That fixes (a) in under a day and leaves key-down alone. The `consumed_presses` idea is sound but reverses a documented decision, so it needs a lat.md and test-anchor update and a clear-on-blur rule. A key_router.rs child module is compatible with tools/check-reachability.sh (it follows `^mod (\w+);`).

## tab-strip-twin-1: Lower region bars re-implement the titlebar tab strip in main.rs; 20 of 22 commits to one also touched the other

- **Lane:** maintainability (1 duplicated source of truth / 10 bin-vs-lib split forcing duplication)
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 5/5, confidence 4/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/main.rs:11444-11648 (render_region_bar)`
- `crates/scribe-client/src/main.rs:11654-11712 (region_tab_interactions)`
- `crates/scribe-client/src/main.rs:11746-11834 (render_region_bar_tab)`
- `crates/scribe-client/src/main.rs:11397-11437 (update_region_drag, end_region_drag)`
- `crates/scribe-client/src/titlebar.rs:1361-1415 (render_tab_children)`
- `crates/scribe-client/src/titlebar.rs:1430-1529 (render_tab)`
- `crates/scribe-client/src/titlebar.rs:1670-1707 (render_group_cells)`
- `crates/scribe-client/src/titlebar.rs:1710-1791 (render_group_badge)`
- `crates/scribe-client/src/titlebar.rs:482-498 (TabChildren::attach)`
- `crates/scribe-client/src/main.rs:11014-11037 (finish_tab_subtree_drag teardown)`

**Evidence**

The same `TabData` is lowered to elements twice. Parallel pieces, read side by side:
- group loop (gap BeforeGroup, badge, gap Before, tab, trailing After gap, track_scroll via painted.strip_scroll): main.rs 11603-11646 vs titlebar.rs 1681-1706 and 1638-1645;
- tab cell style chain (role/aria, flex_grow/shrink/basis TAB_WIDTH, min/max width, overflow, px_2, text_xs, tab_surface, drag_placeholder, tab_probe): main.rs 11788-11816 vs titlebar.rs 1460-1493 (clone report: main.rs:11794-11805 == titlebar.rs:1468);
- tab content (mark, device, agent glyph, AI dot, truncating label, suffix, mirror, close), including the same explanatory comment about `truncate`: main.rs 11818-11831 vs TabChildren::attach;
- project badge with Beads button (hover refresh, toggle pin, stop_propagation on press, workspace-drag arm, on_drag marker): main.rs 11496-11589 vs titlebar.rs 1723-1790;
- in-bar reorder drag: RegionTabDragState + update_region_drag vs TitlebarView DragState + update_drag.
The copies differ in ways that are feature gaps rather than design: region tabs have no focus handle, no keyboard activation and no key handler (main.rs:11836 'Pointer-only, like the rest of this bar'); hover is a group style in one and view state in the other.
Receipts: git log -L on render_region_bar and render_region_bar_tab gives 22 commits; 20 also modify titlebar.rs. Commit messages state the cost: 243984d1 'fix: unify Beads badge icons ... in both titlebar and lower-region badges', a682d93a 'Render both tab-bar paths', 772aa527 'written by the titlebar and the lower bars alike'. render_region_bar (35 commits) and render_region_bar_tab (33) are the 3rd and 4th most-changed fns in main.rs; main.rs<->titlebar.rs is the top client co-change pair (21). Because there are two strips, one physical tab drag has four state holders (TitlebarView.drag, region_chrome.drag, tab_subtree_drag + tab_drag_ghost, GPUI active drag); finish_tab_subtree_drag's comment at 11022-11026 records a past stale-recess bug from clearing only some of them.

**Why it matters**

Every tab-level feature (new glyph, badge behaviour, drag rule, a11y attribute, width rule) must be written twice in two files with different state models (index-keyed entity events vs session-keyed direct mutation). Forgetting the lower bar ships a feature that is missing only in stacked layouts, which the default single-region E2E does not exercise.

**What the auditor ruled out**

Checked what is already shared: titlebar.rs exports tab_surface, tab_foreground, focus_mark, project_header, drop_gap, narrowed_slot, drag_placeholder, tab_min_width, open_tab_edge, the glyph helpers, PaintedTabs and TabDropMotion, so atoms are shared and the duplication is the composition and interaction layer. lat.md/client.md describes lower bars as 'the legacy client's in-region bar' and documents shared painted geometry, not a reason for two renderers. The doc comment at main.rs:11735-11740 explains drag-reorder was added to the lower bar after it was found missing, which supports the gap reading. Not found in specs/017.

**Proposed change**

Stage 1 (M, behavior-preserving): move composition into the lib next to the atoms, e.g. `titlebar.rs` or a new `tab_strip.rs` re-exported from it: `pub fn tab_cell_base(tab, colors, TabCellState { in_hand, show_card, separator }, probe) -> Stateful<Div>`; make `TabChildren` pub with a constructor taking optional mirror/close elements; `pub fn group_cells(tabs, motion, painted, full_gap, |index, tab| tab_el, |index, badge| badge_el) -> (Vec<AnyElement>, Option<(SessionId, usize)>)`; `pub fn group_badge(badge, BadgeIds, BadgeHandlers)` with the press/click/hover/pin closures supplied by each host. Both renderers call these. Stage 2 (L, optional): make a lower bar an instance of the same strip entity emitting session-keyed events, which removes RegionTabDragState/update_region_drag and gives lower bars keyboard focus for free.

**Pinned by**

tests/e2e/visual/titlebar.sh (PR-blocking) and tests/e2e/visual/beads-board.sh for the badge; unit tests lower_region_badge_data_keeps_named_and_unnamed_pills, zero_tab_lower_region_keeps_badge_data, the painted_tabs and titlebar.rs test modules. Add one headless test that renders a two-region stacked layout and asserts the lower bar's tab exposes the same role/aria label and painted width as the titlebar's for the same TabData.

**Enables / depends on**

Stage 2 collapses the four drag-state holders to two and removes ~450 lines from main.rs; unblocks keyboard access to lower-bar tabs.

**Reviewer: what was re-checked**

Read main.rs 11391-11850 side by side with titlebar.rs 482-498, 1361-1529 and 1630-1791. The parallel pieces are real: the group loop (main.rs 11603-11647 vs titlebar.rs 1681-1706 and 1638-1645), the cell style chain (11794-11806 vs 1468-1485, also in dups.txt line 86), the content order (11818-11831 vs TabChildren::attach 484-497, including the same `truncate` comment), and the project badge with Beads button (11496-11589 vs 1723-1790). I re-ran git log -L on render_region_bar and render_region_bar_tab: 22 unique commits, 20 of which also modify titlebar.rs. The auditor's number is exact. Commits 243984d1, a682d93a, 772aa527 exist; main.rs<->titlebar.rs is 21 in coupling.txt. The four drag-state holders are visible in finish_tab_subtree_drag (11014-11027), whose comment records the stale-recess bug. Not in specs/017 or specs/022.

**Reviewer: corrections**

'3rd and 4th most-changed fns' is wrong per xray-main.rs.txt: the order is new 57, render 48, dispatch_server_message 46, render_panes 40, render_region_bar 35, serve_connection 33, render_region_bar_tab 33, so they are 5th and 6th/7th. 'Feature gaps rather than design' is only partly fair: lat.md/client.md:2491 documents the lower bar as painting the same chrome 'minus keyboard tab stops', and :2489 gives a reason for the separate drag state ('held in RegionChrome ... because the view renders those bars itself'). The difference is recorded, though no reason for the keyboard gap is given. The many-file squash commits inflate co-change somewhat, but the commit messages cited do name both bars. The titlebar's hover is view state that also gates show_card (titlebar.rs:1486); the region bar uses a style hover. A shared cell builder must keep that difference.

**Reviewer: assessment of the proposal**

Stage 1 continues what the maintainers already do (tab_surface, drop_gap, narrowed_slot and drag_placeholder were extracted the same way), so the direction is right. Friction the auditor understated: (1) the two hosts are different entity types (Context<TitlebarView> emitting index-keyed events vs Context<TerminalView> mutating by session), so `group_badge(badge, BadgeIds, BadgeHandlers)` needs boxed closures and hits clippy's 5-argument limit; (2) element ids differ (`accessibility_id` vs `region-tab-{session}`) and E2E scripts and AccessKit depend on them; (3) the separator is a border in one and tab_boundary_mark in the other; (4) the titlebar adds track_focus, aria position/size and the focus ring. The cheap, real win is narrower: make TabChildren pub and build both content rows through it, and add `tab_cell_base` for the shared flex/width chain. That removes the two places commit messages keep naming (glyphs and width rules). Badge and group-loop sharing is the larger half and should be a second step. Stage 2 (lower bar as a strip entity) is L and changes focus behavior. GPUI layout chains fail silently (docs/solutions/conventions/gpui-layout-chains-fail-silently-and-only-measurement-catches-them.md), so validation needs the Docker visual E2E (titlebar.sh, workspace-split.sh), not cargo test alone.

## render-pump-1: render() is the only pump for reconcile and outbox work: IPC sends, clipboard writes and drag cancellation happen inside the paint path

- **Lane:** maintainability (render purity / 4 lifecycle)
- **Reviewer verdict:** Partially confirmed; value 3/5; effort M; regression risk high
- **Auditor scores:** Interest 3/5, Exposure 5/5, confidence 3/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/main.rs:16029-16096 (impl Render for TerminalView::render prelude)`
- `crates/scribe-client/src/main.rs:8591-8694 (reconcile_panes)`
- `crates/scribe-client/src/main.rs:14946-15017 (sync_beads_board_strips)`
- `crates/scribe-client/src/main.rs:15194-15274 (sync_ci_run_strips)`
- `crates/scribe-client/src/main.rs:10390-10429 (render_workspace_drag_layers)`
- `crates/scribe-client/src/main.rs:6723-6740 (poll_beads_writes)`
- `crates/scribe-client/src/main.rs:14409-14447 (drive_redraws)`
- `crates/scribe-client/src/main.rs:16001-16026 (mount_synced_view doc)`

**Evidence**

Before building any element, render() runs 26 mutating calls (16030-16075). Several are the sole caller of work that has effects outside the view:
- reconcile_panes (only call site 16046): close_workspace (8647), sink.move_session via follow_session_to_region (8910), stream_session attach (8721), publish_pane_sizes and report_workspace_tree (8691-8692).
- sync_beads_board_strips (only call site 16057): drains panels.take_write() into send_beads_issue_write (tracker mutations), take_request()/take_flow_request() into IPC requests, and take_copy() into write_clipboard (14997-15015).
- sync_ci_run_strips (16056) hands the IPC sink to ci.sync_interest (15270; callee body not read).
- render_workspace_drag_layers cancels a live drag, stops GPUI's active drag and updates the titlebar entity (10419-10427), and re-runs the drag state machine (10429).
Order constraints between the steps exist only as comments ('before the geometry passes', 'after sizing and split-scroll synchronization', 16062-16065).
The codebase already has two other pumps (the drive_redraws pre-notify closure and the poll_window_lifecycle tick), and work has been migrating to them one bug at a time: poll_beads_writes carries the comment 'A toast leaves on this tick, not on whatever repaints next: an idle window has no other frame coming'; mount_synced_view's doc describes a drawer that 'stays open until something unrelated repaints' because the sync runs inside the root's own render. Fix commits of this class: 4a98ecc0 (repaint a root-synced board view in the frame that changed it), b65b5c47 and dbe6e059 (hover moved to the idle tick), 9d7f8105, plus docs/solutions/runtime-errors/edge-triggered-hover-cache-goes-stale.md. `fn render` is the 4th most-changed fn in main.rs (48 commits), render_grid 26, sync_beads_board_strips 17, reconcile_panes 15.

**Why it matters**

Any state that must advance or any queued effect that must leave the process depends on a frame being drawn and on its position among 26 unlabelled steps. New cross-thread or child-surface state means choosing a slot by reading comments; work that must happen with no frame coming is discovered as a bug and then duplicated into a tick (expire_notices now runs in both). Effects in render also make the headless tests depend on drawing a frame to observe IPC.

**What the auditor ruled out**

lat.md/client.md:695 and the reconcile_panes doc explain why reconcile runs on the GPUI thread once per frame (the reader must never touch entities). That justifies the thread, not render as the trigger: the drive_redraws closure already runs on that thread immediately before cx.notify(). The focus polls (sync_lane_tab_focus, sync_flow_focus) are documented as needing `&Window` during render and are left alone here. I did not verify GPUI's behaviour for hidden or minimized windows, so I make no claim that effects stall there; the receipts are the in-code acknowledgements and past fixes.

**Proposed change**

Step 1 (S, behavior-preserving): extract lines 16038-16067 into `fn settle_frame(&mut self, window: &mut Window, cx: &mut Context<Self>)` called as render()'s first statement, grouped into three commented phases (window/focus, topology+strips, geometry+capture) so the ordering contract has one home. Step 2 (M): split the outbox drains out of sync_beads_board_strips into `fn flush_beads_outbox(&mut self, cx)` (take_copy, take_request, take_flow_request, take_write) and call it from the drive_redraws closure and poll_window_lifecycle instead of from render; the strip-height half stays. Step 3 (M): call reconcile_panes from the drive_redraws closure before cx.notify() and keep the render call only until tests show it idle. Step 4: move the 'source region vanished' cancellation at 10419-10427 into reconcile_panes, where regions are retired.

**Pinned by**

Step 1 is pinned by the whole headless suite. For steps 2-3 add characterization tests that queue a panel write / exit a session and assert the ClientMessage appears after a redraw-driver turn without drawing a frame; existing tests background_exit_preserves_the_focused_session and attached_exit_refocuses_its_same_region_sibling cover reconcile outcomes.

**Enables / depends on**

Prerequisite for removing the ambient render-frame mode (render-frame-mode-1) and for making render take `&self`-style read paths.

**Reviewer: what was re-checked**

The facts hold. render() (main.rs 16029-16096) runs about 28 mutating steps before building elements. reconcile_panes has one production caller (16046; three test callers at 23542, 24105, 24191) and can close a workspace (8647), stream a session (8721) and report the tree (8691-8692). sync_beads_board_strips has one caller (16057) and drains take_copy / take_request / take_write / take_flow_request into the clipboard and IPC (14961-15015). sync_ci_run_strips passes the sink to ci.sync_interest (15270). render_workspace_drag_layers cancels a drag and stops GPUI's active drag (10419-10427). poll_beads_writes (6723-6740) carries the 'idle window has no other frame coming' comment and duplicates expire_notices; mount_synced_view's doc (16001-16019) describes the stale-drawer consequence. But much of this is documented design, not drift: lat.md/client.md:695 and the reconcile_panes doc say it 'settles them once per frame', and its body reasons in frames (8638-8642: 'skipped on the frame an adoption rebuilt the regions ... Next frame both are current'). lat.md/client.md:683 says the drag is re-tested every frame on purpose ('level-triggered rather than stale hover caches'). Two of the four receipts (b65b5c47, dbe6e059) are edge-triggered hover caches, a neighbouring bug class; 4a98ecc0 and the poll_beads_writes comment are on point.

**Reviewer: corrections**

`behavior_preserving: true` is correct only for step 1. Steps 2-4 change when effects leave the process. `fn render` is the 2nd most-changed fn (48), not 4th. The count of prelude steps is nearer 28-30 than 26. The claim that headless tests must draw a frame to observe reconcile is weakened by the three tests that call reconcile_panes directly.

**Reviewer: assessment of the proposal**

Step 1 (extract settle_frame) is safe but is mostly a regrouping; on its own it is close to an anti-finding. Step 2 has a hidden coupling: render() itself is what wakes the redraw loop (16031 `generation.wake.notify_one()`), and input handlers call cx.notify() directly without touching the signal (comment at 14427). A drain moved into the drive_redraws closure would still depend on a frame to wake it and would add up to 16 ms; the board and panel enqueue paths would also have to wake the signal. The drain also sits after `panels.retain_regions(&live)` under the same lock (14959-14966), so moving it changes which queued writes survive a region retiring. Step 3 is the risky one: handlers that mutate the shell and notify directly would paint one unreconciled frame, and the adoption-frame skip logic assumes reconcile and paint share a frame. Step 4 contradicts the documented per-frame level-triggered drag check. Smaller change with real payoff: split only the outbox drain into `flush_beads_outbox`, call it from render and from poll_window_lifecycle (as expire_notices already is), and leave reconcile where it is until there is a concrete no-frame failure to point at.

## drag-geometry-1: Drag hit-testing is duplicated in main.rs: the workspace-drag update block has two copies that already diverged, and 'which tab bar is under the pointer' is answered five ways with two definitions of a top-row region

- **Lane:** maintainability (duplicated geometry / hit-testing; what belongs in workspace_drag.rs and pane_shell.rs)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 4/5; effort M; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/main.rs:9586-9616 (refresh_workspace_drag)`
- `crates/scribe-client/src/main.rs:9618-9670 (update_workspace_drag)`
- `crates/scribe-client/src/main.rs:10429 (render_workspace_drag_layers calls refresh)`
- `crates/scribe-client/src/main.rs:10507-10525 (workspace_tab_bar_rect)`
- `crates/scribe-client/src/main.rs:10527-10544 (tab_bar_target)`
- `crates/scribe-client/src/main.rs:10549-10566 (tab_drop_slot_rect)`
- `crates/scribe-client/src/main.rs:10705-10717 (region_body_tab_subtree_target)`
- `crates/scribe-client/src/main.rs:10808-10821 (point_over_tab_bar)`
- `crates/scribe-client/src/pane_shell.rs:603-607 (is_lower_region)`
- `crates/scribe-client/src/pane_shell.rs:745-761 (region_bar_rects)`
- `crates/scribe-client/src/layout.rs:78-80 (Rect::contains)`

**Evidence**

(1) refresh_workspace_drag and update_workspace_drag build the same WorkspaceDragUpdate from the same inputs (clone report: main.rs:9591-9614 == 9646, 20 lines). Commit 99435b1e changed only update_workspace_drag to pass an empty `regions` when `workspace_drag_external` is set, with the comment 'no local zone may resolve under the sibling's preview'. refresh_workspace_drag still passes the full regions and runs on every render during a drag (10429), immediately after the notify that update issues. So in the stacked-sibling case that comment targets, the next frame re-resolves a local zone and paints its highlight under the sibling's preview; finish_workspace_drag prefers the external target, so the visible effect is a double preview, not a wrong commit (read from code, not run).
(2) Five helpers each recompute the tab-bar band of a workspace from shell.region_bar_rects / workspace_rects plus workspace_drag_grid_origin: workspace_tab_bar_rect, tab_bar_target, tab_drop_slot_rect, point_over_tab_bar, and (for the body) region_body_tab_subtree_target. main.rs decides 'top-row region, tabs live in the titlebar' as `rect.y <= f32::EPSILON` (10519, 10536) while pane_shell decides the complement as `rect.y > 0.5` (private is_lower_region). Three of them hand-write point-in-rect with inclusive far edges (10710-10713, 10815-10818, and 9845-9848/10974-10977 for window bounds) where Rect::contains is half-open.
Churn: this stretch was written across b53248ee, 99435b1e, f465d6d0 and 59440751 (two days before HEAD); 16 commits since July touch lines 9496-11390.

**Why it matters**

A rule change in one copy silently misses the other (it already happened once). Any change to where a region's tabs live (for example a third bar placement, or a non-zero grid origin for top-row regions) must be made in pane_shell and in five main.rs helpers with a different threshold, and edge-inclusivity differences make adjacent bars both claim a boundary pixel.

**What the auditor ruled out**

Looked for a reason refresh must ignore the external target: its doc says only 're-evaluate edge arming and zone selection from live pointer + layout', and tear_enabled in both copies already accounts for `workspace_drag_external`, so the regions difference reads as an omission. Checked that pane_viewport-relative top-row rects have y exactly 0 today, so the EPSILON/0.5 mismatch is latent, not a live bug. workspace_drag.rs (lib) already owns zone_at, tear_candidate_at and the state machine and has unit tests, so it is the natural home. lat.md has no statement that these helpers must differ.

**Proposed change**

(a) S: one `fn workspace_drag_update_inputs(&self, pointer: DragPoint, window: &Window, cx: &App) -> (Vec<(WorkspaceId, Rect)>, bool /*divider_blocked*/, Bounds<Pixels>)` used by both refresh and update, carrying the external-target rule once; this changes refresh to match update. (b) M: add to pane_shell.rs `pub enum TabBarBand { Titlebar { x: f32, width: f32 }, Lower(Rect) }` and `pub fn tab_bar_bands(&self, viewport, tab_bar_height, cx) -> Vec<(WorkspaceId, TabBarBand)>` built from is_lower_region, and in main.rs one `fn window_tab_bar_rects(&self, cx) -> Vec<(WorkspaceId, Rect)>` that applies the grid origin. The five helpers become lookups using Rect::contains. No ratchet impact: nothing moves out of the files the scripts parse by function name.

**Pinned by**

workspace_drag.rs unit tests (zone_at, tear arming), pane_shell test lower_regions_reserve_their_tab_bar, tests/e2e workspace-drag coverage added by 5d8d2234. Add a headless test: set workspace_drag_external, call refresh, assert `workspace_drag.preview()` is None; and a table test that tab_bar_target, point_over_tab_bar and workspace_tab_bar_rect agree for points on band edges in a stacked layout.

**Enables / depends on**

First step toward moving the 1,900-line drag cluster (9496-11390, 75 fns, ~17 TerminalView fields) into child modules following the existing `mod project_tabs;` pattern.

**Reviewer: what was re-checked**

(1) refresh_workspace_drag (main.rs 9586-9616) and update_workspace_drag (9618-9670) build the same WorkspaceDragUpdate; dups.txt line 10 shows the 20-line clone. `git log -S` confirms 99435b1e added the empty-regions rule only to update (9639-9645). refresh still passes full regions (9590) and runs on every drag frame (10429). workspace_drag.rs:258-267 returns the candidate immediately when the current preview is None, so the frame after each move re-installs the local zone and render paints it (10455-10462). finish_workspace_drag commits the external target first (10035), so the effect is a wrong highlight, not a wrong commit. Nothing was run. (2) The top-row test is `rect.y <= f32::EPSILON` at 10519 and 10536 and `rect.y > 0.5` in pane_shell.rs:605; tab_drop_slot_rect (10552-10562) uses a third form (anything without a lower bar is top-row). Hand-written inclusive point-in-rect is at 10710-10713 and 10815-10818, and the window-bounds closure is duplicated at 9845-9848 and 10974-10977, while layout.rs:78 Rect::contains is half-open. lat.md/client.md:683 documents the per-frame re-test as intended and gives no reason for the two copies to differ.

**Reviewer: corrections**

In the stacked-sibling case the sibling window covers part of this window, so the stray local highlight is partly occluded; 'double preview' is a cosmetic flicker limited to X11 with two windows overlapping. f465d6d0 is an unrelated commit ('preserve agent snapshot compatibility', 2026-09-24); the recent drag commit is 59440751 (2026-12-21, same day as HEAD, not two days before). region_body_tab_subtree_target tests the region body, not a tab band, so it is four band helpers plus one body helper. The EPSILON/0.5 mismatch is latent, as the auditor said.

**Reviewer: assessment of the proposal**

(a) is sound and small: one inputs builder used by both functions carries the external rule once. It deliberately changes refresh, so it is a fix, not a pure refactor; the proposed headless test (set workspace_drag_external, call refresh, assert preview is None) pins it. (b) is reasonable but larger than needed. A smaller version gets most of it: make PaneShell::is_lower_region the single predicate (pub, or expose `tab_bar_bands`), add one `window_tab_bar_rects` in main.rs that applies the grid origin, and have the four band helpers look up from it. Keep the inclusive far edges unless a test shows they are wrong: switching to Rect::contains changes behavior at the window edge, where a drag pointer is often clamped. No ratchet impact; the helpers are not parsed by tools/check-reachability.sh or check-parity-inventory.sh.

## render-frame-mode-1: An ambient `render_frames` field switches what focused_session() and pane_frame() mean for part of render()

- **Lane:** maintainability (3 invariants in mode flags / render purity)
- **Reviewer verdict:** Partially confirmed; value 2/5; effort M; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 3/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/main.rs:4388-4405 (focused_session, pane_frame)`
- `crates/scribe-client/src/main.rs:4408-4437 (capture_pane_frames)`
- `crates/scribe-client/src/main.rs:13096-13103 (link_at)`
- `crates/scribe-client/src/main.rs:16067-16091 (render: capture, use, reset, then status bar)`
- `crates/scribe-client/src/main.rs:14475-14481 (build_status_model reads shared.active_session)`
- `crates/scribe-client/src/main.rs:3603-3622 (sync_ime)`

**Evidence**

capture_pane_frames (called at 16067) sets `self.render_frames = Some(..)` and `self.render_focused_session = shell.focused_session(cx)`; render() clears both at 16088-16089, after render_grid and before render_status_bar and the overlay builders. While the field is Some, `focused_session()` returns the shell's focused session and `pane_frame()` returns only frozen frames; otherwise they read `shared.active_session` and the live pane registry. `link_at` additionally branches on `self.render_frames.is_some()` to choose try_read over a blocking read, i.e. it uses the field as an 'am I inside render' global. So the answer to 'which session is focused' depends on whether a call sits between two lines of render(): sync_ime, refresh_osc8_hover and everything under render_grid get the shell's answer; sync_find_results, reconcile_panes, render_status_bar (which reads shared.active_session directly) and all event handlers get the reader's. main.rs has 18 `self.focused_session()` call sites, 8 direct `shell.focused_session(cx)` and 18 direct `active_session.lock()` reads. The freeze was introduced on 2026-12-21 in 872925f5; the divergence of exactly these two sources is a documented bug class (docs/solutions/runtime-errors/active-session-diverges-on-background-tab-exit.md, the 'chimera pane').

**Why it matters**

A helper reused from both render and event paths changes meaning without its signature showing it. Moving a statement across line 16067 or 16088, or adding an early return between them, changes which session is treated as focused (or leaves the frozen map installed so later key handlers such as handle_vi_key read stale `vi_mode`). Nothing in the type system marks which helpers are frame-scoped.

**What the auditor ruled out**

lat.md/client.md:749 documents the freeze itself as intended (one immutable PaneFrame per visible session so paint never queues behind a VTE parse); this finding keeps the freeze and objects only to carrying it as hidden mode on the view. Checked for a current early return between capture and reset: none, so no live defect is claimed. Whether clearing before render_status_bar is deliberate is not documented anywhere I found (no mention of render_frames in lat.md).

**Proposed change**

Make the snapshot a value: `struct FrameSnapshot { focused: Option<SessionId>, frames: HashMap<SessionId, Arc<PaneFrame>> }` returned by capture_pane_frames and passed by reference to render_grid/render_panes and the helpers that must read frozen data (pane_content, terminal_images_paint, scrollbar_paint, selection_spans, find_highlights, compose_pane_content's jump button, sync_ime, the render-time link lookup). Delete the two fields and the mode branches; add `fn link_at_frozen(&self, snap, position)` for the try_read variant. Where an argument limit bites, group the existing per-frame inputs with the snapshot into the already-present FocusedPanePaint-style struct.

**Pinned by**

handle_root_key_down_uses_published_modes_during_replay, background_exit_preserves_the_focused_session, visible_split_sibling_activation_takes_pane_focus_not_a_tab_switch, and the visual E2E smoke. Add a test that renders with shared.active_session != shell focus and asserts the focused pane's cursor/IME anchor follow the shell while key routing still follows active_session, to pin today's split before the refactor.

**Enables / depends on**

Easier after render-pump-1 step 1 gives the prelude a single seam.

**Reviewer: what was re-checked**

The mechanism is as described. focused_session() (main.rs 4388-4393) returns render_focused_session while render_frames is Some and shared.active_session otherwise; pane_frame() (4399-4404) switches the same way; link_at (13099) uses `render_frames.is_some()` as an 'inside render' flag to choose try_read. capture_pane_frames sets both fields (4410, 4428) and render clears them at 16088-16089, before render_status_bar, which reads active_session directly (14481). `git log -S` confirms the fields arrived in 872925f5. Tests at 23577 and 23583 reset `view.render_frames = None` by hand, which shows the mode leaking when capture is called outside render. But the code is HEAD itself (2026-12-21), has no fix history, and has no live defect: render is synchronous on the GPUI thread, so no event handler can observe the frozen map, and there is no early return between capture and reset. The cited docs/solutions entry is about active_session vs shell focus diverging, which is the adjacent hazard, not this flag.

**Reviewer: corrections**

Counts: 18 `self.focused_session()` is right; `shell.focused_session(cx)` appears 10 times and `active_session.lock()` 33 times in the file (tests included), not 8 and 18. The claim that a stale map could reach handle_vi_key requires a panic or an early return that does not exist today.

**Reviewer: assessment of the proposal**

Threading a FrameSnapshot value works in principle, but it is not compiler-checked the way the finding implies. After the fields are deleted, any render-path helper that still calls `self.focused_session()` or `self.focused_pane()` (for example through focused_grid_bounds or link_at) compiles and silently switches from shell focus to active_session, or goes back to taking the pane lock during paint. About ten helpers are frame-scoped (sync_ime 3607, pane_content 8920, terminal_images_paint 8963, scrollbar_paint 12257, refresh_osc8_hover 13061, link_at 13100 and the selection/find/jump-button readers), and clippy's 5-argument limit will force a bundle struct. Smaller change with most of the payoff: keep the frozen map as a field, but stop overloading the two accessors. Add explicit `frame_focused_session()` and `frozen_frame(id)` for the render path, make focused_session() and pane_frame() always live, and turn link_at's branch into a `link_at_frozen` variant. That removes the hidden meaning switch in under a day. Do the proposed pin test first (render with active_session != shell focus).

## grid-gesture-owner-1: The grid's pointer-gesture owner is spread over seven state slots and three hand-ordered press/move/release chains

- **Lane:** maintainability (3 Option clusters encoding a state machine (pointer routing))
- **Reviewer verdict:** Partially confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 3/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/main.rs:1170-1188 (enum GridDrag)`
- `crates/scribe-client/src/main.rs:2050-2079 (struct PointerState)`
- `crates/scribe-client/src/main.rs:12070-12082 (press_grid)`
- `crates/scribe-client/src/main.rs:12152-12187 (move_over_grid)`
- `crates/scribe-client/src/main.rs:12191-12219 (release_over_grid)`
- `crates/scribe-client/src/main.rs:12225-12247 (release_board)`
- `crates/scribe-client/src/main.rs:12439-12492 (press_scrollbar, drag_scrollbar, release_scrollbar)`
- `crates/scribe-client/src/main.rs:6030-6057 (forward_mouse_release)`
- `crates/scribe-client/src/main.rs:14900-14906 (render_grid on_mouse_up_out)`

**Evidence**

A left press over the grid is claimed by exactly one of: board resize, workspace divider, pane divider, scrollbar thumb, jump button, pane focus, link open, mouse reporter, selection. The claim is recorded in different places: `pointer.drag: GridDrag` (Selecting, Link, JumpButton), `pointer.divider_drag`, `pointer.workspace_divider_drag`, `scrollbars.drag` plus the per-pane `state.drag`, the resize/card-drag state inside `shared.beads_boards`, `pointer.report_button`, and the terminal's selection-drag guard. move_over_grid and release_over_grid each re-probe these in their own order, and the release path needs special cases that its comments attribute to past defects: the unconditional end_selection_drag at 12199 ('leaving it stuck set ... permanently block a later repaint') and the GridDrag::Link swallow at 12206 ('a release with no press'). on_mouse_up_out (14900-14906) releases only the jump button and the board, not dividers, scrollbar or the reporter. Each new chrome gesture added one more slot and one more arm per chain: link 791f59b0 (Aug 8), card drag 9666bafd (Aug 15), jump button 873cfdd6 (Aug 16), selection guard 9d7f8105 (Aug 20). GridDrag's own doc says it exists because loose flags 'stop reading as a state machine', but it covers three of the nine owners.

**Why it matters**

Adding a tenth gesture means choosing a position in three chains and a new slot, then auditing every release path (in-grid release, release outside, window blur) for the new slot. Mutual exclusion between slots is not enforced, so a missed reset leaves two owners set and the next move is routed by whichever chain checks first.

**What the auditor ruled out**

Read docs/solutions/conventions/a-surface-that-handles-a-gesture-must-claim-it.md: it rejects teaching the grid's release path about overlays painted above it. This proposal does not do that; it only unifies the grid's own claim state, and overlays keep stopping their own events. The press order in press_grid is documented and matches that convention. I did not find a fix commit for the on_mouse_up_out asymmetry, so I do not claim it is a live bug (GPUI may deliver the in-bounds listener in those cases).

**Proposed change**

Extend the existing enum instead of adding slots: `enum GridGesture { Idle, Selecting, Link, JumpButton(SessionId), PaneDivider(DividerDrag), WorkspaceDivider(WorkspaceDividerDrag), ScrollbarThumb(SessionId), BoardResize(WorkspaceId), Reported(MouseButton) }` stored as `pointer.gesture`. press_grid sets it from the first claimant; move_over_grid is `match self.pointer.gesture`; release_over_grid and on_mouse_up_out both call one `fn end_grid_gesture(&mut self, event: Option<&MouseUpEvent>, cx)` that does `match std::mem::replace(&mut self.pointer.gesture, GridGesture::Idle)`. `scrollbars.drag` and the two divider Options go away; the Beads card drag stays in BeadsBoards because the board element starts it. Fits a bin child module `grid_pointer.rs` alongside the forward_mouse_* fns.

**Pinned by**

Characterization tests needed, using the oracle the convention doc recommends: scripted press/move/release sequences with mouse tracking enabled asserting the exact send_pty_bytes output (zero report frames for chrome gestures, paired press/release for forwarded ones), one sequence per current owner plus release-outside. Existing: hover_focus_requires_enabled_button_free_different_pane, focused_jump_button_survives_render_and_consumes_space, mouse_reporting unit tests.

**Reviewer: what was re-checked**

The spread of state is real: GridDrag covers Selecting / Link / JumpButton (main.rs 1175-1188); dividers live in pointer.divider_drag and pointer.workspace_divider_drag (2054-2056); the thumb in scrollbars.drag plus per-pane state.drag (12456-12461); board resize and card drag in shared.beads_boards (12225-12247); the reporter in pointer.report_button (2060). press_grid, move_over_grid and release_over_grid each probe them in their own order (12070-12082, 12152-12187, 12191-12219). The on_mouse_up_out asymmetry is stronger than the auditor claimed. GPUI's on_mouse_up fires only when the hitbox is hovered and on_mouse_up_out only when it is not (gpui div.rs:206-219, 276-289). The listeners sit on the `terminal-grid` div (14858), which excludes the titlebar and status bar. Nothing in the client calls capture_pointer. divider_drag and workspace_divider_drag are cleared only at 12211-12212, scrollbars.drag only at 12486 (and on session retire, 12336), and GridDrag::Selecting only via finish_selection. drag_divider (12036-12063) and extend_selection (5845) do not check that a button is held. So a divider, thumb or selection drag released over the titlebar, status bar or outside the window appears to stay armed and follow the next bare pointer motion over the grid. That is read from code, not executed.

**Reviewer: corrections**

The proposal to fold `Reported(MouseButton)` into one enum contradicts documented intent. The PointerState doc (2046-2049) says the reporter fields sit beside `drag` on purpose 'so forwarding a press to a mouse-tracking application leaves the client's own selection state untouched', and release_over_grid's first comment (12192-12198) describes one gesture that is both a selection and a forwarded release. The reporter also tracks middle and right buttons while left can be selecting. So `behavior_preserving: true` is wrong for the proposal as written, and 'nine owners in one enum' overstates what can be unified. The cited commits (791f59b0, 9666bafd, 873cfdd6, 9d7f8105) exist and match.

**Reviewer: assessment of the proposal**

Unify only the left-button chrome gestures: extend GridDrag with PaneDivider(DividerDrag), WorkspaceDivider(WorkspaceDividerDrag) and ScrollbarThumb(SessionId), and delete the two divider Options and scrollbars.drag. Keep report_button / report_cell separate, keep the board state in BeadsBoards, and keep the per-pane ScrollbarDrag payload. The highest-value part is one `end_grid_gesture` called from both on_mouse_up and on_mouse_up_out (14897-14903), which would close the apparent stuck-drag path above. That is a behavior change and needs a decision on whether an outside release should finish or cancel a selection (copy-on-select fires in finish_selection). Confirm the stuck-drag path in a headless test first: press on a divider, dispatch a MouseUp at a titlebar position, then a bare MouseMove over the grid, and assert the ratio does not change. A grid_pointer.rs child module is compatible with the reachability script.

## Examined and found sound

- reconcile_panes settling reader state on the GPUI thread once per frame (8591-8694): documented in lat.md/client.md:695 and in the fn doc; internal ordering (adopt topology, workspace info, retain skipped on the adoption frame) is explained and matches the active-session learning. Only its trigger (render) is questioned, in render-pump-1.
- ensure_focus (15818-15836): now a containment check (`focus.root.contains_focused`) plus a modal handle, as the focus-allowlist learning prescribed (910cb4b8); the allowlist is gone.
- Find overlay owning keys by router precedence without GPUI focus: deliberate and documented; the gap is only in the key-up/IME paths (key-owner-router-1).
- Capture-phase routing for the palette and remote picker (15931-15934): needed because focus sits on a child handle; consistent with handle_overlay_key.
- shell.placements()/region_bar_rects recomputed 8 and ~6 times per frame: pure functions of the layout, no evidence of drift or measured cost; not a finding.
- mount_synced_view cached-vs-live branch (16020-16026): unusual but carries a precise rationale tied to GPUI invalidation during the root's own render.
- prompt_bar_metrics as the single source for reserved and painted strip height (14684-14692, 14781-14789): good single source of truth.
- CiBandFrame built once in sync_ci_run_strips and consumed by both reservation and render_ci_run_bars: reservation and paint cannot disagree.
- build_status_model called twice when a hover URI is shown (14576, 14602): intentional so the fitted right group carries over.
- sync_lane_tab_focus / sync_row_focus / sync_flow_focus polling focus per frame: documented GPUI limitation (no per-element focus callbacks); idempotent.
- press_grid priority order (12070-12082): documented, and chrome-before-application matches the gesture-claim convention.
- cross_window_pointer_supported and cursor_anchored_transfer_placement cfg splits: small, justified platform gates.
- translate_overlay_chord yielding to configured bindings (13457-13475): precedence is unit-tested in keybindings and documented.

## Not covered

Read in outline only or partially: workspace-drag zone/ghost/settle rendering (10196-10385); the tail of the tab-drop finish/settle path (11038-11390: commit_local_tab_drop, commit_external_tab_drop, begin_tab_transfer, settle helpers, apply_pending_drop_focus, cancel_tab_subtree_drag, render_tab_drag_overlay); scrollbar fade/hover/layout (12255-12438); command palette and find open/sync (12516-12740); context menu, jump-button accessibility and link-open observation (12862-13290, only link_at read); dialog/update routing (13359-13445); render_ci_run_bars body, flow node controls, render_beads_boards and render_beads_panels (15351-15700); remote picker probes, tracing init, window sizing and WindowBackend (16129-16480). Callee bodies not read: apply_saved_position/apply_saved_window_state/apply_saved_desktop/apply_pending_minimize/capture_geometry, publish_pane_sizes, sync_tabs, ci.sync_interest. Nothing was executed: the three behaviours in key-owner-router-1 and the double preview in drag-geometry-1 are derived from reading code and the vendored GPUI source, not reproduced. The Beads ledger is an embedded Dolt database not present in the checkout (.beads has only interactions.jsonl), so I could not check whether any finding is already tracked.
