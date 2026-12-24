# Audit findings: duplication-drift

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Cross-cutting duplication lens over Rust crates + dist/ + apps/mobile.

Layout is where duplication concentrates. Eight binary split-tree enums exist: client in-memory `LayoutNode` (panes, layout.rs) and `WindowNode` (workspaces, workspace_layout.rs); wire `PaneTreeNode`/`WorkspaceTreeNode` (scribe-common protocol.rs, server-persisted per window); mobile wire `PaneNode`/`WorkspaceNode` (remote-core layout.rs); disk `PaneSnapshot`/`WorkspaceLayoutSnapshot` (restore_state.rs). Three direction enums, five converters. Live client state is owned by `PaneShell` (per-tab `PaneTree` entities + PaneId->SessionId) and `TabSessions` (strip); `WorkspaceTree`/`WindowLayout` owns only region topology in production, but still carries a full legacy per-slot tab model. Server `WorkspaceManager` owns `window_trees` and edits wire trees directly.

Per-session retained metadata flows ManagedSession -> LiveSession -> SessionInfo (IPC) / HandoffSession (handoff + crash dump) as flat field copies in session_manager.rs and ipc_server.rs.

Session re-homing has three transaction families in ipc_server.rs (TransferWorkspace, TransferTab, MoveWorkspace), each validate -> stage env -> commit -> finalize.

Already single-sourced or guarded: key encoding (remote-core), screen replay (common), launchd plists (include_str equality test), settings key tables (parity test), dev .deb payload (byte-compare smoke test), hook channel (all adapters go through scribe-hook-helper). The five shell-integration scripts are at feature parity and are tested under real shells.

Most dups.txt [PP] hits outside layout are inline test fixtures, not production.

## split-tree-twins-1: Pane and workspace split trees duplicate every algorithm; a fix applied to one copy left pane-divider drag resizing the wrong split

- **Lane:** maintainability (1 duplicated source of truth / parallel implementations (drifted))
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 3/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/layout.rs:481 (set_ratio_node: matches only a split whose DIRECT child is the target leaf)`
- `crates/scribe-client/src/layout.rs:337 (split_rect), :512 (equalize_node), :559-719 (ranges_overlap, candidate_distance, best_candidate_in_direction, wrapped_candidate_*), :179-185 (MIN_RATIO/MAX_RATIO)`
- `crates/scribe-client/src/divider.rs:29-38 (Divider.first_pane), :97-112 (collect_dividers_inner), :115 (first_leaf_of), :123 (split_rects), :22-25 (MIN/MAX_DRAG_RATIO 'mirrors the layout tree clamp')`
- `crates/scribe-client/src/workspace_layout.rs:690 (split_rect), :1041-1115 (WorkspaceDivider, start_workspace_drag, workspace_drag_ratio), :1211-1228 (set_workspace_ratio_in: first/second subtree containment), :1241-1265 (count_workspace_leaves, equalize_workspace_node), :668 (count_workspaces, a second leaf counter), :1271-1416 (workspace directional focus), :874-887 (direction converters), :902/:1002/:1114/:1222 (literal 0.1..0.9 clamps)`
- `crates/scribe-client/src/main.rs:12053-12062 (drag_divider -> set_pane_ratio(drag.first_pane, ..))`
- `crates/scribe-client/src/pane_shell.rs:1359-1363 (set_pane_ratio), :1716 (wire_direction)`
- `crates/scribe-client/src/restore_replay.rs:734 (snapshot_direction)`
- `crates/scribe-common/src/protocol.rs:2253-2260, :2369-2379 (third leaf-count/equalize copy)`

**Evidence**

The client has two binary split trees with the same node shape, LayoutNode (panes) and WindowNode (workspaces), and each algorithm is written once per tree: rect splitting (3 copies incl. divider.rs), divider collect/hit-test/drag (divider.rs vs workspace_layout.rs:1035-1207), ratio set, equalize, leaf count, contains, sibling-promoting removal, and ~150 lines of directional focus each (layout.rs:559-719 vs workspace_layout.rs:1271-1416, differing only in identifier names and the `_ws` suffix). SplitDirection is field-for-field identical to protocol::LayoutDirection and has 4 hand-written converters.

Co-change receipts: 8b02ea7a, a281b9a1, d6c6bebc ('preserve ratios across pane and workspace splits') and ee9d7279 ('rebalance splits') each edit the pane and workspace copies together.

Drift receipt: a281b9a1 changed set_workspace_ratio_in from 'split whose direct child is the workspace' to 'first subtree contains first_ws AND second subtree contains second_ws' (its doc: 'ensures the correct split is found even when the same leaf appears as the first leaf of nested splits'). The pane copy was not changed. Tracing today's code for tree H{ V{A,C}, B } (split A sideways, then split A again downward): collect_dividers_inner gives both dividers first_pane = A; dragging the outer H divider calls set_ratio_node(root, A); the root's children are a Split and Leaf(B), so it recurses and sets the INNER V split's ratio. The dragged seam does not move and the A/C seam jumps. No test covers this: divider.rs's nested test only counts dividers, and tests/e2e/visual/pane-workspace-layout.sh drags a two-pane divider only. Traced by reading, not executed.

**Why it matters**

Any change to split geometry, focus rules, ratio limits or divider identity has to be made twice in the client (three times for equalize/contains, which the wire tree also has), with nothing forcing the copies to agree. The one known fix that went to a single copy left a user-visible bug in the other for nine months. Ratio bounds are spelled in 3 constant pairs plus 4 literals.

**What the auditor ruled out**

Read lat.md/client.md 'GPUI Layout Entities', 'Pane Tree Model' and line 681 (dividers): no statement that pane dividers intentionally address the innermost split. Checked every caller of set_ratio_for_pane/set_pane_ratio (only the drag path). Checked git history of both ratio setters (a281b9a1 diff, 2bd35bbe). Searched unit and E2E tests for a nested first-subtree drag (none). Checked the two directional-focus copies for a deliberate behavioral difference: only that the pane version derives the wrap viewport from rect bounds and the workspace one takes it as a parameter. grep of .beads/interactions.jsonl for divider/set_ratio: not tracked.

**Proposed change**

Step 1 (S, bug fix): give Divider and DividerDrag a `second_pane` (first leaf of the second subtree), add `LayoutTree::set_ratio_between(first, second, ratio)` using the same containment rule as set_workspace_ratio_in, thread it through PaneTree::set_ratio and PaneShell::set_pane_ratio, and add a unit test for H{V{A,C},B} asserting the outer ratio moves.

Step 2 (M, behavior-preserving): new lib module crates/scribe-client/src/split_tree.rs with `enum SplitNode<L> { Leaf(L), Split{direction, ratio, first, second} }` plus generic `rects`, `dividers`, `set_ratio_between`, `equalize`, `leaf_count`, `remove_leaf`, one `RATIO_MIN/MAX`, and a free `nearest_in_direction<Id: Copy + PartialEq>(current, direction, &[(Id, Rect)], viewport)`. Make `LayoutNode = SplitNode<PaneId>` and `WindowNode = SplitNode<WorkspaceSlot>` (WindowNode's 50 uses are all inside workspace_layout.rs). Replace `SplitDirection` with `pub use scribe_common::protocol::LayoutDirection as SplitDirection` and delete the 4 converters. divider.rs then serves both levels and workspace_layout.rs:1035-1416 goes away.

Ratchets: tools/check-reachability.sh follows `crate::` references transitively from main.rs, so a split_tree module used by layout.rs is reported wired; no ratchet parses these files' contents.

**Pinned by**

Existing: layout.rs tests (directional_focus_*, next_pane_cycles_*, swap_panes_*, close_pane_*), divider.rs tests (6), workspace_layout.rs tests (roundtrip_*, split_workspace_equalizes_ratios, remove_workspace_preserves_sibling_ratios, workspace_focus_*, directional_move_*), pane_tree.rs tests, tests/e2e/visual/pane-workspace-layout.sh phases 5 and 7a. Needed: the nested-divider characterization test in step 1 (it should fail before the fix).

**Enables / depends on**

Shrinks workspace_layout.rs by roughly 400 lines before legacy-tab-model-4 removes more; makes wire-tree-leaf-conventions-2's shared walkers easier to reuse for the in-memory trees.

**Reviewer: what was re-checked**

Re-read both trees. The bug trace holds: crates/scribe-client/src/divider.rs:106 stores only first_leaf_of(first) per divider; main.rs:12059 passes drag.first_pane to PaneShell::set_pane_ratio (pane_shell.rs:1359-1363) -> PaneTree::set_ratio (pane_tree.rs:117) -> layout.rs:481-495 set_ratio_node, which only matches a split whose DIRECT child is the leaf. For H{V{A,C},B} (split_node at layout.rs:382-407 builds exactly this when A is split twice) the root has children Split and Leaf(B), so it recurses and sets the inner V ratio with a ratio computed from the outer divider's x extent. The workspace twin (workspace_layout.rs:1211-1228) uses subtree containment of both ids. git show a281b9a1 (2026-03-26) changed only set_workspace_ratio_in and added second_workspace; the layout.rs hunk in that commit left set_ratio_node untouched. No test covers it: divider.rs nested test only counts dividers, pane_tree.rs:282 tests a two-pane clamp, tests/e2e/visual/pane-workspace-layout.sh phase 5 (lines 342-373) drags a two-pane divider. Duplication is literal: split_rect x3 (layout.rs:337, divider.rs:123, workspace_layout.rs:690, also in dups.txt), directional focus layout.rs:559-719 vs workspace_layout.rs:1271-1416 identical apart from names, equalize/leaf-count x3 incl. protocol.rs:2253/2369, 4 direction converters (workspace_layout.rs:874/882, pane_shell.rs:1716, restore_replay.rs). No impls on SplitDirection/LayoutDirection anywhere, so the alias is feasible. Not in specs/017, specs/022 or .beads/interactions.jsonl; lat.md/client.md:677-681 documents no innermost-split intent.

**Reviewer: corrections**

(1) WindowNode has 75 textual uses (not 50), all in workspace_layout.rs. (2) Ratio bounds: two named const pairs (layout.rs:179-182, divider.rs:22-25) plus literals at workspace_layout.rs:902, 1002, 1114, 1222, not three pairs. (3) d6c6bebc and ee9d7279 touch pane_tree.rs + workspace_layout.rs (the entity wrapper, not layout.rs). (4) The directional-focus twins were both written in 528a932a (2026-03-27) and have not changed since; layout.rs/divider.rs have had only chrome-related commits since July. The co-change evidence is real but old, so Step 2's payoff is about preventing the next drift, not current churn. (5) Ratchet note is incomplete: tools/reachability-baseline.txt:27-28 records 'counts modules-total 79 / modules-wired 79', so adding split_tree.rs fails `just reachability` until both counts are bumped.

**Reviewer: assessment of the proposal**

Step 1 is right and small: carry the second subtree's first leaf on Divider/DividerDrag and select the split by containment, plus a unit test on H{V{A,C},B}. It is a deliberate behavior change, so it is not a refactor. Step 2 works but is more invasive than needed: WorkspaceSlot is a non-Copy leaf (close_node's dummy-leaf take at layout.rs:434-438 has no equivalent, and remove_workspace also fixes focus), WindowNode::Workspace must be renamed to Leaf across 75 sites, and WindowLayout::rearrange_workspace already round-trips through the wire tree, so a generic node does not remove the third copy in protocol.rs. A smaller change gets most of the payoff: export one split_rect and one RATIO_MIN/MAX from layout.rs, make the focus helpers generic over the id (`&[(Id, Rect)]` + viewport) and call them from workspace_layout.rs, and reuse divider.rs's rect/hit/drag math for workspace dividers once Divider carries both ids. That deletes roughly 250 lines without touching the node enums. The SplitDirection alias is safe and can go either way.

## wire-tree-leaf-conventions-2: WorkspaceTreeNode leaf conventions (parallel session_ids/pane_trees arrays, None = single pane, prune-collapses-split) are re-implemented by about 40 walkers across client and server

- **Lane:** maintainability (1 change amplification + 3 invariants living in conventions)
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 4/5, confidence 4/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-common/src/protocol.rs:2081-2109 (WorkspaceTreeNode::Leaf: session_ids, pane_trees 'parallel to session_ids', active_tab_index), :2142 (active_tab_index_after_departure), :2243 (workspace_tree_contains)`
- `crates/scribe-server/src/workspace_manager.rs:595 (workspace_leaf_tabs), :861-904 (take_tab_subtree: pane_trees.resize), :906-939 (insert_tab_subtree), :958 (collect_pane_sessions), :1537-1552 (tree_tab_for_session: 'may be shorter'), :1554 (pane_tree_contains), :1565 (collect_tree_sessions)`
- `crates/scribe-server/src/ipc_server/session_layout.rs:121-146 (tabs_of), :163-185 (workspace_node), :190-205 (pane_node)`
- `crates/scribe-server/src/ipc_server.rs:6712 (apply_tab_order_from_tree)`
- `crates/scribe-client/src/pane_shell.rs:1681 (pane_node_to_wire), :1708 (first_session), :1736-1757 (region_tab_payload), :1770 (collect_wire_tab_order), :1780-1787 (wire_tab_pane_tree), :1795-1817 (wire_leaf_display_tabs), :1846 (collect_pane_sessions), :1860 (prune_pane_node), :1889-1942 (prune_workspace_node)`
- `crates/scribe-client/src/workspace_layout.rs:927-957 (node_to_tree: Leaf tree stored as None)`
- `crates/scribe-client/src/restore_replay.rs:548, :611, :627`

**Evidence**

A workspace leaf encodes its tabs as three loosely coupled fields. The rules that make them meaningful exist only in comments and are restated wherever a leaf is read or written: pane_trees may be shorter than session_ids (workspace_manager.rs:1539, resize-before-edit at :877 and :922, `.get(index).and_then(Option::as_ref)` in session_layout.rs:132 and pane_shell.rs:1786); a single-pane tab is stored as None, never as a Leaf tree (pane_shell.rs:1747-1750, :1916-1919, workspace_layout.rs:939-940); a tab's identity is its session_ids entry, not its tree's first leaf (comment at pane_shell.rs:1906-1910); active_tab_index may be out of range and must be clamped or remapped after filtering (pane_shell.rs:1806, :1897-1905, session_layout.rs:128-142).

Counted by function: 41 production functions recurse over WorkspaceTreeNode or PaneTreeNode (server workspace_manager 9, session_layout 3, ipc_server 1; client pane_shell 9, workspace_layout 7, restore_replay 3; protocol 7; plus 2 in scribe-test). The 'filter leaves, collapse a split with one surviving side' algorithm is written 5 times (pane_node_to_wire, prune_pane_node, prune_workspace_node, session_layout::workspace_node, session_layout::pane_node). 'All tab sessions in order' is written 3 times with different names (collect_tree_sessions, collect_wire_tab_order, apply_tab_order_from_tree's walk) and 'all pane sessions' twice under the same name with different dedup behavior (server :958 dedups, client :1846 does not).

Receipts: cf56c6eb fixed active-index-after-removal being computed differently in three places and introduced the shared active_tab_index_after_departure and workspace_tree_contains ('the private generic finder duplicated the same any-match walk'); c01e728a deduped two leaf traversals 'leaving the existence and emptiness predicates free to drift apart'; docs/solutions/conventions/pane-split-session-becomes-a-tab.md records a P1 where the client's model could not faithfully fill per-tab pane_trees ('The wire format is the durable statement of intent'), fixed by f58fe9b2. Coupling data: protocol.rs<->workspace_manager.rs 7, ipc_server.rs<->workspace_manager.rs 9, main.rs<->pane_shell.rs 16 co-changes since mid-August.

**Why it matters**

Every feature that touches tabs-in-regions (tab move, tear-out, project grouping, mobile layout, restore pruning) adds another hand-written walk that must re-derive the same four rules, on both sides of the IPC boundary. A walker that forgets one rule compiles and passes single-pane tests, then misfiles a split tab or restores the wrong active tab after reconnect, which is the bug class the three receipts describe. The shared helpers added so far cover workspace topology only; nothing shared knows what a 'tab' is.

**What the auditor ruled out**

Checked that the wire shape is frozen (lat.md/protocol.md tree section, serde(default) fields, handoff persistence), so the proposal adds methods only and changes no serde. Checked that the ratchet scripts parse only the ClientMessage/ServerMessage enums in protocol.rs (tools/check-reachability.sh:247, check-parity-inventory.sh:497). Checked whether an accessor layer already exists: only extract_workspace/insert_workspace_at_edge/swap_workspaces and the two helpers from cf56c6eb. Verified each listed walker by reading it. Not tracked in .beads/interactions.jsonl (grep pane_trees).

**Proposed change**

Add crates/scribe-common/src/workspace_tree.rs holding inherent impls for the existing wire types (types stay in protocol.rs; move the current tree ops at protocol.rs:2134-2379 there too and re-export the two public free functions):
- `PaneTreeNode::{sessions() -> impl Iterator, contains(SessionId), first_session(), filter_map_leaves(f) -> Option<Self>}` where filter_map_leaves owns the collapse rule;
- `WorkspaceTreeNode::{leaves() -> impl Iterator<Item = LeafRef>, leaf(id), leaf_mut(id), filter_map_leaves(f)}`;
- `LeafRef::tabs() -> impl Iterator<Item = (SessionId, Option<&PaneTreeNode>)>` (hides the shorter-array rule), `active_tab()` (clamped), and `LeafMut::{take_tab(session) -> Option<(SessionId, Option<PaneTreeNode>)>, insert_tab(index, ..), set_tabs(..)}` which normalise Leaf-tree-to-None and maintain active_tab_index through active_tab_index_after_departure.
Then migrate callers in this order, one commit each: workspace_manager.rs (take/insert_tab_subtree, tree_tab_for_session, collect_*), session_layout.rs (tabs_of and the two collapse fns via filter_map_leaves with a mapping closure), pane_shell.rs (wire_tab_pane_tree, prune_*, collect_*), ipc_server.rs:6712.

**Pinned by**

Server: workspace_manager.rs tests (pane_tab_moves_between_top_and_lower_regions_in_both_directions, moving_an_inactive_tab_activates_it_in_the_destination, tab_subtree_move_handoff_round_trips_and_refusals_mutate_nothing, tab_for_session_names_each_panes_tab_root, workspace_leaf_predicates_scan_all_duplicate_workspace_leaves, session_order_follows_the_reported_tree), ipc_server/tests/session_observer.rs for the mobile layout. Client: pane_shell.rs tests around wire_tree/region_tab_payload/prune (lines 2023-2496), workspace_layout.rs roundtrip_* tests. Add unit tests for the new accessors covering short pane_trees, out-of-range active index, and one-sided collapse.

**Enables / depends on**

Removes about 300 lines from workspace_manager.rs and pane_shell.rs; gives legacy-tab-model-4 a direct wire-to-snapshot path; stops protocol.rs growing by moving tree ops out of it.

**Reviewer: what was re-checked**

Read the type (protocol.rs:2081-2109) and the walkers. The conventions are restated at each site as claimed: resize-before-edit at workspace_manager.rs:877 and :922; 'may be shorter' at :1539; `.get(index).and_then(Option::as_ref)` at session_layout.rs:130-133 and the cloned/flatten variant at pane_shell.rs:1786; Leaf-tree-to-None at pane_shell.rs:1747-1750, :1916-1919 and workspace_layout.rs:939-940; active-index clamp/remap at pane_shell.rs:1806, :1897-1905 and session_layout.rs:128-142. My own count of production functions matching on the Split variants reproduces the tally (workspace_manager 9, pane_shell 9, protocol 7, workspace_layout 7, restore_replay 3, session_layout 3, ipc_server 1, scribe-test 2). The one-sided collapse is written 5 times (pane_shell.rs:1681, :1860, :1889; session_layout.rs:163, :190). collect_pane_sessions exists twice with different dedup (workspace_manager.rs:958 dedups, pane_shell.rs:1846 does not). Receipts check out: cf56c6eb and c01e728a (both 2026-08-29) are exactly consolidation-after-drift commits, f58fe9b2 and docs/solutions/conventions/pane-split-session-becomes-a-tab.md exist. Ratchets only read the ClientMessage/ServerMessage enums from protocol.rs (check-reachability.sh:247, check-parity-inventory.sh:497). Not dispositioned in specs/017 or 022.

**Reviewer: corrections**

(1) region_tab_payload (pane_shell.rs:1736) matches on a tree node but is not a recursive walker. (2) The five collapse walkers do not share a type: pane_node_to_wire reads LayoutNode, and session_layout's two produce remote-core PaneNode/WorkspaceNode. `filter_map_leaves(f) -> Option<Self>` therefore covers only prune_pane_node and prune_workspace_node; the other three need a fold with a caller-supplied split constructor or stay as they are. (3) The finding omits a fifth convention the accessors must encode: a workspace id can appear in more than one leaf, and callers deliberately differ between first-match (workspace_leaf_tabs, workspace_manager.rs:592-610) and any-match (workspace_leaf_is_empty :941-956, pinned by workspace_leaf_predicates_scan_all_duplicate_workspace_leaves at :1960).

**Reviewer: assessment of the proposal**

Sound and behavior-preserving, since only inherent methods are added and no serde shape changes; inherent impls in a second scribe-common module are legal. Hidden coupling to respect: leaf(id)/leaf_mut(id) must state first-match semantics and leave an any-match predicate for emptiness; take_tab's session list must keep the server's dedup plus the 'insert tab id at 0 if its tree does not contain it' rule (workspace_manager.rs:886-893); active_tab() clamping differs today between the client (min with len-1) and session_layout (remap after filtering), so one accessor cannot silently replace both. Best payoff per line is a per-leaf `tabs()` iterator yielding (SessionId, Option<&PaneTreeNode>) and a `LeafMut` that owns resize/normalise/active-index upkeep; migrate workspace_manager.rs and pane_shell.rs first and leave the cross-type collapse walkers for last or out. Add the edge-case accessor tests (short pane_trees, out-of-range active index, duplicate leaves) before migrating callers; with those in place the pure-function migration is checkable by unit tests on both sides.

## session-meta-clump-3: Per-session retained metadata is a flat field clump copied by hand through seven production struct literals; one new field touches 14-22 files

- **Lane:** maintainability (1 change amplification / hand-mirrored structs with conversion code)
- **Reviewer verdict:** Partially confirmed; value 3/5; effort M; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 5/5, confidence 4/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/session_manager.rs:186-215 (ManagedSession metadata fields), :268-297 (from HandoffSession), :415-443 (from PreparedSessionLaunch)`
- `crates/scribe-server/src/ipc_server.rs:1657-1695 (LiveSession fields), :9278-9305 (start_session: destructure ManagedSession, rebuild LiveSession), :9353 (ai_provider derivation), :10993-11017 (build_info -> SessionInfo), :12464-12480 (copy_live_session_for_agent), :15174-15205 (stage_for_handoff -> HandoffSession)`
- `crates/scribe-server/src/handoff.rs:202-290 (HandoffSession; 'appended to preserve older positional fields')`
- `crates/scribe-common/src/protocol.rs:2505-2550 (SessionInfo)`

**Evidence**

The set {shell_name, title, icon_title, task_label (+ legacy codex_task_label), cwd (+ reported flag), context, ai_state, ai_provider_hint, ai_launch_origin, shell_tool, prompt_state, cell_width/height, env_window_id, env_envelope_id} is declared as loose fields on ManagedSession, LiveSession, HandoffSession and (mostly) SessionInfo, and moved between them by five field-by-field literals plus one 30-name destructure (ipc_server.rs:9278-9282).

Derivation rules are restated at each hop rather than owned once: 'effective provider = ai_state.provider, else hint' appears at ipc_server.rs:9353, :11014 and :15196-15200; 'codex_task_label mirrors task_label' at :11009 and :15187 with the inverse 'task_label.or(codex_task_label)' at session_manager.rs:279-282; the cwd_reported <-> CwdSource mapping at ipc_server.rs:9297 and :15189 and session_manager.rs:285.

Fan-out receipts (files under crates/ touched by the commit that introduced each field): ai_launch_origin 14 (eb74e7df), icon_title 16 (00f4e179), cwd_reported 19 (59440751), shell_tool 22 (30e0c834). The recurring core is always protocol.rs, handoff.rs, handoff_tests.rs, ipc_server.rs, session_manager.rs, plus test fixtures. Fixture literals: `HandoffSession {` is spelled out in full 14 times (handoff_tests 5, ipc_server tests 4, state_dump 2, scribe-test 2, session_manager test 1) and `SessionInfo {` 15 times, so every field addition edits all of them. These are the three top hotspots in the measured data (ipc_server.rs 123 commits, protocol.rs 62; protocol.rs<->ipc_server.rs 25 co-changes).

**Why it matters**

Adding a retained per-session property means editing two structs, four to five literals and about 29 fixture literals, and re-deciding at each hop how it maps to the wire. The compiler catches a missing field in a literal but not a wrong derivation, and a field deliberately defaulted in stage_for_handoff or build_info is silently lost on upgrade or reconnect. bbd992e5 ('keep prompt and AI state across a client restart') and 9ecd0a8d ('preserve resumed sessions') are fixes of that shape.

**What the auditor ruled out**

Checked that HandoffSession is positionally encoded (comment at handoff.rs:281 and the append-only field order), so serde(flatten) or reordering is not an option and the wire struct must stay as is. Checked state_dump.rs: it reuses HandoffState rather than adding another copy. Checked that LiveSession fields are private to ipc_server (comment at :12460), so the new type must live where both modules can use it without widening visibility beyond pub(crate). Looked for an existing shared metadata type: none (SessionMetadata does not exist). Not tracked in .beads/interactions.jsonl.

**Proposed change**

New crates/scribe-server/src/session_meta.rs with `pub(crate) struct SessionMeta` holding the clump, embedded as one `meta` field in ManagedSession and LiveSession (start_session then moves `meta` instead of naming 15 fields). In the same file, the only conversions: `SessionMeta::from_handoff(&HandoffSession)`, `SessionMeta::write_handoff(&self, &mut HandoffSession)`, `SessionMeta::session_info(&self, ids, launch_id, git_branch) -> SessionInfo`, and `effective_ai_provider()`. HandoffSession and SessionInfo keep their exact field order and serde attributes. Add `HandoffSession::minimal(session_id, workspace_id, child_pid)` and a `SessionInfo` test builder in scribe-test's ipc_fixtures, and convert the 29 literals to builder-plus-overrides. Order: (1) builders and fixture conversion, no production change; (2) introduce SessionMeta in ManagedSession; (3) LiveSession; (4) move the three conversions.

**Pinned by**

crates/scribe-server/src/handoff_tests.rs (round-trip and version tests), workspace_manager.rs workspace_tree_survives_handoff_roundtrip, crates/scribe-server/tests/replay_roundtrip.rs, ipc_server/tests/agent_compat.rs, scribe-test terminal_image_handoff.rs, and the func E2E session-exit-status/smoke. Before step 2, add a golden-bytes test that encodes one fully populated HandoffSession and one SessionInfo and compares to a checked-in fixture, so the refactor cannot change the positional layout.

**Enables / depends on**

Cuts the per-field edit count from roughly 15+ files to about 4; the golden fixture also serves any wire-evolution audit of handoff.

**Reviewer: what was re-checked**

The clump and its hand copies are real: ManagedSession fields session_manager.rs:186-215 with literals at :268-297 and :415-443; LiveSession fields ipc_server.rs:1657-1695; the 29-name destructure and rebuild at ipc_server.rs:9278-9305; build_info :10993-11017; stage_for_handoff :15174-15205. The effective-provider rule is written three times (ipc_server.rs:9353, :11014, :15193-15197) and codex_task_label mirroring at :11009 and :15187 with the inverse at session_manager.rs:279-282. But several supporting claims do not hold. Both wires are named maps: handoff.rs:71-78 and :490-493 say v6 switched to rmp_serde::to_vec_named, and IPC framing uses to_vec_named (framing.rs:60); positional order only matters for best-effort decode of pre-v6 senders. Literal counts are about half what is stated. Per-field fan-out counted by files whose diff actually adds the field is 12 (ai_launch_origin, eb74e7df), 14 (icon_title), 15 (shell_tool) and 6 (cwd_reported, 59440751), not 14-22; the stated numbers are all crate files in those feature commits. bbd992e5 fixed prompt state never being retained anywhere, which a shared struct would not have prevented. Every struct literal is exhaustive, so the compiler already forces each hop to be visited; the unguarded part is the derivations.

**Reviewer: corrections**

(1) HandoffSession and SessionInfo are named-map encoded today, not positional; a golden test should pin key names and defaults, not position. (2) Full `HandoffSession {` literals: 8 (1 production at ipc_server.rs:15176; fixtures at ipc_server.rs:17792, :19741, session_manager.rs:1467, handoff_tests.rs:73, :153, state_dump.rs:356, scribe-test terminal_image_handoff.rs:704), not 14. `SessionInfo {` literals: 10 (1 production + 9 fixtures), not 15. About 16 fixture literals, most already wrapped in per-file helper fns, not 29. (3) The three structs do not hold the same shapes: cwd_reported is bool on ManagedSession, a three-state CwdSource on LiveSession (ipc_server.rs:1615-1619) and Option<bool> on the wire; env_window_id is Option on ManagedSession/HandoffSession and required on LiveSession; cell sizes are clamped with .max(1) only on restore; LiveSession adds ai_state_revision, git_branch_cache and focused_issue. (4) Possible existing drift not mentioned: copy_live_session_for_agent (ipc_server.rs:12477) sends the raw ai_provider_hint while build_info sends the effective provider; I did not establish whether that is deliberate.

**Reviewer: assessment of the proposal**

Embedding one `meta` field would work but costs more than stated: roughly 260 `.title/.cwd/.ai_state/...` accesses in crates/scribe-server/src would become `.meta.x`, mostly in ipc_server.rs (123 commits since July), so merge-conflict exposure is high, and the type mismatches above mean SessionMeta either adopts LiveSession's richer types or keeps conversion code anyway. A SessionInfo test builder cannot live in scribe-test for the client's fixtures (chrome_metadata/tests.rs, session_lifecycle.rs, main.rs) unless the client takes that dev-dependency; it would have to be a constructor in scribe-common. Smaller change with most of the payoff: add `LiveSession::effective_ai_provider()` and use it at the three sites; move build_info and the HandoffSession literal into two LiveSession methods next to each other (`session_info(...)`, `to_handoff(...)`) and add `ManagedSession::from_handoff` beside them so the three mappings (provider, task-label mirror, cwd source) sit in one place; add a named-key golden test for HandoffSession and SessionInfo. Do the full SessionMeta embed only if a later field addition still hurts. Either variant is mechanical and compiler-checked, with handoff_tests.rs round-trips and the :777 prior-layout test as pins.

## legacy-tab-model-4: WindowLayout/WorkspaceTree still carry the ported per-slot tab model and report events that nothing in the running client uses; a fix commit and lat.md treat it as live

- **Lane:** maintainability (9 dead weight that is also a second source of truth)
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 5/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/workspace_layout.rs:48-71 (WorkspaceSlot.tabs/active_tab, TabState), :147-231 (active_tab, add_tab, add_tab_with_pane_tree, remove_tab, update_tab_session, is_workspace_empty), :365 (split_workspace_with_id), :430 (update_split_direction_for), :598-650 (WorkspaceSlot::{active_tab, next_tab_index, prev_tab_index, tab_count, reorder_tab}), :844, :1013`
- `crates/scribe-client/src/workspace_tree.rs:26-39 (WorkspaceTreeEvent, pane_to_session), :139-199 (add_tab, add_tab_with_pane_tree, remove_tab, set_active_tab), :276-280 (report)`
- `crates/scribe-client/src/pane_tree.rs:18-28, :131-134 (PaneTreeEvent::Changed)`
- `crates/scribe-client/src/pane_shell.rs:462-518 (wire_tree/fill_regions: the real report source), :1427-1519 (restore_snapshot via scratch WindowLayout), :1530-1554 (adopt_restored)`
- `crates/scribe-client/src/main.rs:8247-8258 (report_workspace_tree, called from 10 sites)`
- `crates/scribe-client/src/lib.rs:12-17 (doc claims the workspace model emits the ReportWorkspaceTree payload)`
- `lat.md/client.md:661-667`

**Evidence**

The running shell keeps tabs in TabSessions and panes in per-tab PaneTree entities; pane_shell.rs:465-469 says so and fill_regions overwrites every leaf's tab payload from them. WindowLayout is used live only for region topology and slot metadata (name, accent, project_root).

The ported tab model is still there. Caller search over crates/ (non-definition lines):
- no caller at all, tests included: is_workspace_empty, split_workspace_with_id, update_split_direction_for, next_tab_index, prev_tab_index, reorder_tab, WindowLayout::active_tab/active_tab_mut; update_tab_session is referenced only by its own recursion.
- callers only in the defining module's tests: WorkspaceTree::add_tab, WorkspaceTree::remove_tab, WindowLayout::remove_tab, LayoutTree::swap_panes.
- WorkspaceTreeEvent and PaneTreeEvent have no subscriber outside their own files' tests, yet every WorkspaceTree mutation serialises the whole tree and emits it (workspace_tree.rs:276-280).
- production use of slot tabs is as a scratch conversion format for cold-restart snapshots: live PaneTree -> wire PaneTreeNode (pane_node_to_wire) -> scratch WindowLayout tab with freshly allocated PaneIds (add_tab_with_pane_tree) -> PaneSnapshot.

Receipts that this misleads: (a) cf56c6eb is a fix commit (beads scribe-wv7y/scribe-9d7d) to WindowLayout::remove_tab justified by 'this model's active_tab rides ReportWorkspaceTree, so the server persisted the wrong index'; at that commit `git grep remove_tab(` shows the same test-only callers as today and no event subscriber, so the fixed path could not reach the server. The sentence is still in the doc comment (workspace_layout.rs:209-214) and in lat.md/client.md:667. (b) lat.md/client.md 'GPUI Layout Entities' records that TabState.focused_pane had to be renamed restored_focused_pane 'because a same-named focused_pane invited a runtime read that returned whatever the last snapshot recorded'. (c) lib.rs:12-17 and workspace_tree.rs:1-9 document an automatic report that does not exist; the real one is 10 manual report_workspace_tree calls in main.rs.

**Why it matters**

Two models answer 'which tabs does this region have and which is active'. Only one is true at runtime, but the other has the more obvious API, passing tests, and documentation saying it feeds the server. Work lands on the wrong one (receipt a), runtime code reads stale fields from it (receipt b), and the cold-restart path has to round-trip through it, re-deriving active tab and focused pane a second time.

**What the auditor ruled out**

Searched every method name across crates/ for non-definition uses and separately for `cx.subscribe`/`subscribe_in` on either entity in main.rs and pane_shell.rs. Confirmed the real report path (main.rs:8254 -> PaneShell::wire_tree). Checked the state at cf56c6eb with git grep. Read lat.md/client.md:649-676: it describes the ported model and the events as designed, not as intentionally unwired. The crate has a lib target, which is why rustc's dead_code lint does not flag pub items; `just reachability` checks modules, not functions. PaneTree::equalize and WorkspaceTree::equalize_ratios are live (passed as paths at pane_shell.rs:1369-1371), so they are not in the list. Not tracked in .beads/interactions.jsonl.

**Proposed change**

Step 1 (S, deletion only): remove the functions with no production caller listed above together with their tests, remove WorkspaceTreeEvent, PaneTreeEvent, WorkspaceTree::report's serialise-and-emit (keep cx.notify()), and WorkspaceTree.pane_to_session; correct lib.rs:12-17, workspace_tree.rs:1-9, the remove_tab doc and lat.md/client.md:661-667 (then `lat check`).

Step 2 (M): give restore a direct path. Change snapshot_window_restore to take the topology plus a `Vec<(WorkspaceId, Vec<SnapshotTab>)>` built by PaneShell from TabSessions and its PaneTrees (wire PaneTreeNode to PaneSnapshot directly), and have adopt_restored consume the same shape from RebuiltWindow, so neither needs WorkspaceSlot.tabs. Then delete WorkspaceSlot.tabs/active_tab, TabState, add_tab_with_pane_tree, set_active_tab and node_to_tree's leaf branch; WindowLayout::to_tree becomes the topology-only node_topology_to_tree it effectively already is in production.

**Pinned by**

Step 1: compile plus existing pane_shell.rs tests (wire_tree, lines 2023-2496) and workspace_layout.rs topology/ratio/rearrange tests. Step 2: pane_shell.rs restore tests using prepare_replay and the PaneSnapshot/WorkspaceSnapshot fixtures (test module from line 1946), restore_replay.rs and restore_state.rs tests, and the cold-restart E2E recipes. Add one test that a split tab with a non-first focused pane survives restore_snapshot -> adopt_restored before changing the path.

**Enables / depends on**

Do step 1 before split-tree-twins-1 so the generic tree is not asked to support dead operations; step 2 is simpler after wire-tree-leaf-conventions-2 provides tab accessors.

**Reviewer: what was re-checked**

Re-ran the caller search and read the sites. No non-definition reference in crates/ for is_workspace_empty, update_split_direction_for, next_tab_index, prev_tab_index, reorder_tab; split_workspace_with_id is referenced only by a doc comment (workspace_layout.rs:388); update_tab_session only by its own recursion (:225, :1024-1025); WindowLayout::active_tab/active_tab_mut only by each other and tests. WorkspaceTree::add_tab/remove_tab/add_tab_with_pane_tree/set_active_tab (workspace_tree.rs:139-199) are called only from that file's tests; the production add_tab_with_pane_tree/set_active_tab calls at pane_shell.rs:1466, :1489 and restore_replay.rs:487, :498 are on a scratch WindowLayout. WorkspaceTreeEvent and PaneTreeEvent appear nowhere outside their own files; the only subscribers are test sinks (workspace_tree.rs:330, pane_tree.rs:159). The live report is PaneShell::wire_tree (pane_shell.rs:483-486) = topology from WorkspaceTree::to_tree plus fill_regions from TabSessions, sent by main.rs:8247 (10 call sites). In production the live WorkspaceTree's slots never receive tabs and pane_to_session stays empty, so every report() serialises a topology-only tree and emits it to nobody. Receipt (a) holds: cf56c6eb's message says the fixed path 'rides ReportWorkspaceTree', and `git grep` at that commit shows remove_tab called only from tests and no event subscriber. lat.md/client.md:657-667 and lib.rs:12-17 still describe the events as the report path. No spec, ratchet or doc states the ported model is kept on purpose.

**Reviewer: corrections**

Additional dead items: WorkspaceSlot::tab_count (only workspace_tree.rs tests) and WorkspaceSlot::active_tab() (tests only). Still live and to be kept until Step 2: WindowLayout::active_tab_for_workspace_mut (pane_shell.rs:1515), add_tab_with_pane_tree, set_active_tab, TabState and its use in TabTrees::restore_tab (pane_shell.rs:204-226) and restore_replay.rs:483-544, :663-705. All 15 #[gpui::test]s in workspace_tree.rs and pane_tree.rs assert through event sinks (report_sink at workspace_tree.rs:321-338, change_counter at pane_tree.rs:155-167), so removing the events means rewriting those tests onto cx.observe or to_tree(), not just deleting a few.

**Reviewer: assessment of the proposal**

Step 1 works and is compiler-validated: any missed caller fails the build. Keep cx.notify(); convert the entity tests' sinks to observation rather than deleting coverage of split/ratio/rearrange. It also needs lat.md/client.md:649-667 rewritten (the remove_tab wiki-link at :667 will dangle) and `lat check`, which is outside cargo. No suppression-ratchet impact (no #[allow]/#[expect] in these files) and the reachability module set is unchanged. Step 2 is feasible because the persisted snapshot types (WorkspaceSnapshot/TabSnapshot/PaneSnapshot) do not change, but it rewires cold-restart restore: placeholder session ids, pane-id allocation order and the launch-id zip in restore_tab_snapshot (restore_replay.rs:489-546) depend on add_tab_with_pane_tree's depth-first pairing. Land the proposed split-tab/non-first-focus characterization test first and run the cold-restart E2E before merging Step 2. The automatable rating applies to Step 1 and to Step 2 only once that test exists.

## session-rehome-triplet-5: Three hand-copied 're-home sessions to another window' commit bodies in ipc_server.rs have drifted: TransferTab skips the input-lease revoke the other two perform

- **Lane:** maintainability (1 parallel implementations of one algorithm (drifted))
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/ipc_server.rs:7954-7989 and :8028-8058 (TransferWorkspace capability/control checks, written twice)`
- `crates/scribe-server/src/ipc_server.rs:8061-8087 (commit_workspace_transfer per-session loop: revoke at :8076-8080, conditional pacer discard at :8081-8083)`
- `crates/scribe-server/src/ipc_server.rs:8276-8318 and :8320-8356 (TransferTab checks, written twice), :8368-8392 (commit_tab_transfer per-session loop: no revoke)`
- `crates/scribe-server/src/ipc_server.rs:8582-8617 (validate_workspace_move_control, the single shared check the newer path uses), :8669 (transfer_viewers), :8776-8815 (commit_cross_window_move: revoke at :8793-8797), :8826-8832 (sever_moved_session_routes: unconditional pacer discard, with rationale)`
- `crates/scribe-server/src/ipc_server.rs:8115-8182 (finalize_workspace_transfer) vs :8834-8949 (finalize_workspace_move + cleanup_workspace_move_routes)`
- `crates/scribe-server/src/session_control.rs:248-256 (InputAuthority::revoke: 'Owner reclaim, ownership transfer and close revoke')`
- `lat.md/server.md:1848-1852`

**Evidence**

TransferWorkspace, TransferTab and MoveWorkspace each implement validate -> stage env re-bind -> commit under the same three write guards -> finalize. The per-moved-session bookkeeping is the same operation in all three but is written three times, and the copies differ:
- input_authority.revoke(): present in commit_workspace_transfer and commit_cross_window_move, absent in commit_tab_transfer. fe1d8559 (2026-10-21) added the revoke to the two bodies that existed; commit_tab_transfer was added nine days later by 99435b1e as a new copy without it. lat.md/server.md:1850 states the rule: 'desktop attachment and session moves revoke it'. When the torn-out tab is its workspace's only tab, WorkspaceManager::transfer_tab delegates to transfer_workspace (workspace_manager.rs:504-506), so the identical registry move revokes or not depending on which message the client sent.
- pending resize: the two transfer bodies discard it only if no sink remains; the move body discards unconditionally and documents why the conditional rule is wrong for a session that left its window (:8817-8825).
- the viewer-list closure is inlined twice (:8061-8071, :8368-8378) although transfer_viewers exists; attachment/env-envelope cleanup is duplicated between :8125-8150 and :8928-8948; capability checks are written four times for the transfers versus once for moves.

Impact of the missing revoke is currently limited: the destination window's first non-additive attach revokes anyway (attach_flow.rs:253-256), so a phone holding control keeps it only between the transfer commit and that attach, and finalize's after_control_change cannot hand back a geometry override in that window. The team already deduped part of this area once for the stated reason that copies were 'free to drift apart' (c01e728a), and the next feature added a new copy.

**Why it matters**

The next per-session obligation on re-homing (as mobile control was in October) must be added in three commit bodies and two finalizers that live 300-700 lines apart in a 21.8k-line file; the October change shows one being missed within days. The invariant 'a moved session keeps no lease, no stale sink and no pending resize from its old window' is enforced by convention at each site.

**What the auditor ruled out**

Read all three paths end to end. Checked whether the missing revoke is covered elsewhere: listed every `.revoke()` call (session_access.rs:78, mobile_control.rs:165/:239, ipc_server.rs:8080/:8797, attach_flow.rs:255); only the later attach covers it, and not in additive (share) mode where no exclusive lease exists. Initially suspected finalize_workspace_move lacked notify_desktop_window; refuted, broadcast_share_roster calls it (ipc_server.rs:11314). Checked lat.md/server.md for an exception for tab tear-out: none. Read docs/solutions/conventions/typed-transactions-need-precommit-failure-outcomes.md for intended structure. WorkspaceManager's own three check_* functions are properly layered and are not part of this finding. Not tracked in .beads/interactions.jsonl.

**Proposed change**

In ipc_server.rs next to sever_moved_session_routes, add `fn rehome_session(session: &mut LiveSession, destination: WindowId, workspace: Option<WorkspaceId>, viewers: impl Iterator<Item = &TransferViewer>) -> SessionAttachment` that sets env_window_id (and workspace_id when given), revokes input authority, severs sinks, discards the pending resize, and returns the attachment handle. Call it from all three commit loops. Use transfer_viewers(share) in both transfer commits. Extract `validate_transfer_control(shares, source, target, writer, probe, capability)` and call it from the four transfer check sites. Make finalize_workspace_transfer call cleanup_workspace_move_routes instead of its inline copy. No protocol or lock-order change; the helper takes guards already held.

**Pinned by**

scribe-test workspace_transfer.rs and the ipc_server inline tests built on transfer_handoff (from line 19727), workspace_manager.rs transfer_* and cross_window_* tests, tests/e2e/visual/workspace-cross-window.sh. Intentional behavior changes to pin with new tests: a TransferTab of a session with a live mobile lease leaves no holder after commit; a transfer with another sink still attached drops the pending paced resize.

**Enables / depends on**

Removes roughly 150 lines from the hottest server file and gives any ipc_server split a single place for re-homing rules.

**Reviewer: what was re-checked**

Read all three commit bodies. commit_workspace_transfer (ipc_server.rs:8072-8086) sets env_window_id, revokes input authority (:8076-8080), severs sinks and discards the pending resize only if no sink remains. commit_cross_window_move (:8785-8801) revokes (:8793-8797) and calls sever_moved_session_routes, which discards unconditionally with a written rationale (:8817-8832). commit_tab_transfer (:8379-8391) sets env_window_id and workspace_id and severs, with no revoke. git show fe1d8559 (2026-10-21) adds the two revokes; 99435b1e (2026-10-30) adds commit_tab_transfer. The rule is stated at lat.md/server.md:1850 ('desktop attachment and session moves revoke it') and session_control.rs:248-250, and lat.md/server.md:654 says TransferTab shares TransferWorkspace's severance and finalizer, so there is no documented exception. The shared finalizer still calls after_control_change for tab transfers (:8170-8172) on the assumption the commit revoked. WorkspaceManager::transfer_tab delegates to transfer_workspace for a sole tab (workspace_manager.rs:504-507), so the same registry move revokes or not by message type. Other duplication verified: the viewer closure inline at :8061-8071 and :8368-8378 equals transfer_viewers (:8669-8682); finalize_workspace_transfer's attachment/env cleanup (:8125-8150) equals cleanup_workspace_move_routes (:8928-8948); the capability/control checks are written four times (:7964-7982, :8039-8054, :8286-8302, :8338-8353). Impact is bounded as stated: the destination window's first non-additive attach revokes (attach_flow.rs:253-256). Not tracked in specs or the beads ledger.

**Reviewer: corrections**

The four transfer check sites are not identical in order: the pre-checks test capability, then target collision, then may-type (:7968-7982), while the under-guard re-checks test capability, may-type, then collision (:8043-8054). One shared function will change which refusal wins when both apply. The transfer checks also do not require a Local controller identity, unlike validate_workspace_move_control (:8598), so the move validator cannot be reused for transfers.

**Reviewer: assessment of the proposal**

Workable. Split it so the pure extractions land separately from the behavior changes. Behavior-preserving and safe: use transfer_viewers in both transfer commits, call cleanup_workspace_move_routes from finalize_workspace_transfer, and extract a sync `validate_transfer_control(share, shares, writer, probe, capability)` keeping one refusal order (pick the commit-side order and note it). Behavior changes, each with a new test: add the revoke to commit_tab_transfer (one line, the actual defect), then decide whether transfers should adopt the unconditional pending-resize discard; a transfer target is a fresh window, but a remaining sink can exist (sharing or a mobile client), and the move path's rationale applies equally. A single `rehome_session` helper is reasonable once both changes are agreed; it must stay lock-free under the caller's guards (live_sessions write -> window_shares -> workspace_manager) as commit_cross_window_move's doc requires.

## hook-repair-sentinel-6: macOS decides whether AI-hook setup is current by a hand-kept sentinel in Rust that does not track the registration table or skill rendered by the setup scripts

- **Lane:** maintainability (1 same decision known in two languages)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/hook_setup.rs:42-71 (repair_ai_hooks_on_startup_inner), :84-104 (claude_needs_setup), :107-131 (codex_needs_setup), :239-266 (needs_claude_setup, needs_codex_setup, has_session_end_hook)`
- `dist/setup-claude-hooks.sh:147-170 (SCRIBE_HOOKS table), :249-355 (generated agent skill install)`
- `dist/ai-hook-codex.sh:26-32 (old event names kept 'in between' upgrade and re-registration)`
- `dist/debian/postinst:1172-1221 (Linux reruns the setup scripts on every configure)`
- `tests/install/postinst-regressions.sh:361, :401 (rerun refreshes the skill to a new revision)`

**Evidence**

On Linux, postinst reruns setup-claude-hooks.sh and setup-codex-hooks.sh on every package configure; the scripts own the hook table and render the agent skill from the installed CLI, and are idempotent with atomic writes (19697879, 89479417). On macOS the only trigger is the client's startup repair, which runs a script only when its own Rust heuristic says setup is missing: SKILL.md does not exist, or no line of the config contains both the bundled adapter path and the literal `session_end`.

That heuristic is a second, lossy copy of 'what a current registration looks like'. Receipt: 338db183 had to change it from `contents.contains(expected_hook)` to has_session_end_hook precisely because a new hook event had been added and existing macOS installs would otherwise never get it. Nothing ties it to the table, so the next table change needs the same manual bump.

Consequences visible in the code today: an in-place app update keeps the same /Applications/Scribe.app paths, so once session_end is registered and SKILL.md exists, the scripts never run again. A skill re-rendered from a newer CLI command tree is not installed on macOS (the Linux regression test at postinst-regressions.sh:401 exists to prove the rerun does refresh it), and the Codex adapter's compatibility branch for pre-consolidation event names, justified as covering the gap until setup reruns, has no end condition on macOS. The Pi extension takes the other approach in the same file and reruns its idempotent script at every packaged startup (hook_setup.rs:11-15, :223-236).

**Why it matters**

Each change to the hook table or skill content in dist/setup-*.sh needs a matching edit to a Rust string heuristic compiled only on macOS (its tests are `cfg(all(test, target_os = "macos"))`), or macOS users silently keep the previous registration. The failure is invisible on Linux CI's default path.

**What the auditor ruled out**

Grepped crates/ for any other invocation of the setup scripts or of repair_ai_hooks_on_startup (only main.rs:17319) and the updater modules for a post-update hook step (none). Looked for a skill revision stamp in the scripts or Rust (only the fake revision in the postinst regression test). Read the module doc (hook_setup.rs:1-15): the stated purpose is fresh DMG installs, and it does not claim to handle updates. Did not verify on a Mac. Not tracked in .beads/interactions.jsonl.

**Proposed change**

Make the scripts the only owner of the answer. Add a `--check` mode to setup-claude-hooks.sh and setup-codex-hooks.sh that computes the desired settings and skill text exactly as today, compares with what is on disk, and exits 0 (current) or 10 (would change) without writing. hook_setup.rs calls `--check` and runs the script when it reports a change, and needs_claude_setup, needs_codex_setup and has_session_end_hook are deleted. If the extra python3 start at launch is a concern, key the check on a stamp file holding the bundle's CFBundleVersion so it runs once per installed version. The same flag lets postinst skip no-op rewrites.

**Pinned by**

tests/install/postinst-regressions.sh (script idempotence and skill refresh), hook_setup.rs macOS tests (to be replaced by a test that runs `--check` against fixture configs, which can run on Linux CI because it only needs bash and python3). Add a script-level test: after changing the table, `--check` on a config registered by the previous table exits 10.

**Enables / depends on**

Gives the Codex adapter's legacy event-name branch a real sunset condition.

**Reviewer: what was re-checked**

hook_setup.rs:84-131 and :239-266 decide 'current' from SKILL.md existing plus one config line containing both the bundled adapter path and `session_end`; the scripts run only when that says no (:55, :64). The only invocations of the setup scripts are hook_setup.rs, dist/debian/postinst:1178-1210 (every configure) and the justfile; crates/scribe-server/src/updater* has no hook step. 338db183 changed the heuristic to has_session_end_hook when SessionEnd was added. I found a stronger receipt than the one cited: 2257247e (2026-11-09) changed the skill description text in both dist/setup-claude-hooks.sh and dist/setup-codex-hooks.sh (advertising scribe://tab/<uuid> references) with no change to hook_setup.rs, so an existing macOS install with SKILL.md present has not received it, while Linux gets it at the next package configure. The skill body is also regenerated from the CLI's clap tree (lat.md/client.md:999), so any agent-CLI change has the same effect. lat.md documents the sentinel as the design (client.md:999 'reruns those scripts when the managed skill is missing'; server.md:1630 'macOS startup repair requires that exact adapter/event line'), so this is a designed mechanism with a gap, not an oversight; the docs do not claim content refresh on macOS.

**Reviewer: corrections**

The scripts already skip writes when content is unchanged ('already up to date', setup-claude-hooks.sh:92-100, :245, :359; pinned by tests/install/postinst-regressions.sh:390-396), so a separate `--check` mode is not needed to make reruns safe. The macOS unit tests do run in CI (quality.yml has a macOS leg); what is missing is any test tying the heuristic to the script's table. The repair runs synchronously in main before any window mode is chosen (main.rs:17319).

**Reviewer: assessment of the proposal**

`--check` would work but duplicates what the scripts already do and costs the same bash + python3 + `scribe agent skill` start as a real run. Smaller alternative: on packaged macOS, run both scripts whenever ~/.claude or ~/.codex exists, exactly as repair_pi_extension_if_enabled does (hook_setup.rs:223-236), and delete needs_claude_setup, needs_codex_setup, has_session_end_hook and their macOS-only tests. To avoid paying two interpreter starts on every launch, gate on a stamp file holding the bundle version plus resources path, or move the call off the startup path. Things to preserve: the scripts' own handling of a foreign SKILL.md and a user-owned statusLine (they will now print the 'refusing' notice to stderr on each run, which run_setup_script logs as a warning at :167-173, so the stamp matters); dev builds stay skipped. Update lat.md/client.md:999, :3814 and server.md:1630. This is a behavior change in macOS-only code, so it cannot be validated by a Linux cargo run.

## Examined and found sound

- Screen replay (client session_lifecycle.rs vs common screen_replay.rs): single implementation in scribe-common; the 26-line clone in dups.txt is a test fixture (session_lifecycle.rs:464-496 is inside `mod tests`).
- Keyboard encoding: one encoder in scribe-remote-core/src/keyboard.rs; client input.rs is a 93-line GPUI adapter; mobile simple.rs TerminalKey/Held/AgentState/RunState are flutter_rust_bridge DTOs with exhaustive `From` impls, so the compiler enforces the mirror.
- Shell integration x5 (bash/zsh/fish/nu/pwsh): I built a feature matrix (OSC 133 A-D, OSC 7/2, ScribeContext, ScribeAiLaunch, CodexTaskLabelCleared, restore file, SCRIBE_ENV_PERSIST gate, baseline emit) and all five are at parity. Moving the env diff into the helper is ruled out by documented intent (scripts skip the ~15 ms helper start when the diff is empty). They are tested under real shells in shell_integration.rs; churn was concentrated on 2026-07-29..08-02 with one fix since.
- launchd plist known in dist/macos/*.plist and scribe-common macos_launchd.rs: pinned by include_str! equality tests at scribe-client/src/server_lifecycle.rs:1331 and :1339.
- Settings key tables (settings/model.rs, values.rs, apply.rs; 6 co-changes each): three string-keyed tables, but settings/mod.rs:46 every_page_control_routes_through_apply walks every control through read and apply, so a missing arm fails a test.
- Debian asset lists: I diffed the stable and dev lists in scribe-server/Cargo.toml and they are identical modulo the scribe/scribe-dev prefix (24 entries each); the dev payload is byte-verified by tests/install/dev-package-smoke.sh. The stable list, dist/macos/build-dmg.sh and docker/Dockerfile.func are not covered by that test but are consistent today and change rarely.
- dups.txt [PP] hits that are not production: the 6-way clone across url_detect/vi_mode/split_scroll/smart_selection/selection/search (TestDims), beads_board/beads_panel/beads_flow `colors()`, and the HandoffSession literals at ipc_server.rs:17799 and :19748 are all inside inline test modules.
- Server-injected env var names (session_manager.rs:850-914, shell_integration.rs:144-208) vs env_store/delta.rs EXCLUSION_SET: the set omits SCRIBE_SHELL_INTEGRATION and KITTY_WINDOW_ID, but only changes after the startup baseline are persisted, so injected values do not reach the store. Low risk; a shared const list would be tidier but nothing forces it.
- AI state mirrors (common AiState -> remote-core AgentState -> mobile AgentState): exhaustive matches at each hop (session_access.rs:505-510, simple.rs:232-242). Adding WaitingForBackground touched 14 code files (8b6eb595), but those were genuine consumers plus the hook-helper string parser.
- Hook channel: ai-hook-claude.sh, ai-hook-codex.sh and pi-extension.ts all speak one protocol through scribe-hook-helper; task-label normalisation exists in Python and TypeScript by documented design (lat.md/server.md:1359).
- WorkspaceManager's three check_* paths (workspace_manager.rs:429, :548, :696): transfer_tab delegates to transfer_workspace for a sole tab and all use the shared WorkspaceTreeNode edit ops; properly layered.
- remote-core layout.rs (PaneNode/WorkspaceNode/Axis): a separate read-only mobile wire format behind its own version; converted from the server tree in one place (session_layout.rs).
- Version constants: REMOTE_PROTOCOL_VERSION, HANDOFF_VERSION, SESSION_VERSION, BEADS_BOARD_PROTOCOL_VERSION and AGENT_SURFACE_VERSION are each defined once; Info.plist version is injected by build-dmg.sh.

## Not covered

Nothing was executed (read-only rule), so the nested pane-divider bug in split-tree-twins-1 and the macOS behavior in hook-repair-sentinel-6 are code traces, not reproductions.

Not examined in depth:
- dist/debian/postinst (1,244 lines) upgrade orchestration against the Rust updater and macOS restart path: outlined only. It re-implements process identity, XDG path resolution and a config migration in shell and is a plausible further duplication.
- dist/setup-codex-hooks.sh (943 lines): header and call sites only.
- dist/pi-extension.ts (1,333 lines): grep-level only.
- apps/mobile/lib Dart sources (7.7k lines): sizes only; keys.dart's key mapping and connection.dart were not read.
- Client-side per-session state in main.rs (one Arc<Mutex<HashMap<SessionId, _>>> per property, the consumer half of session-meta-clump-3): left to the main.rs auditor.
- IPC message change amplification (protocol.rs <-> ipc_server.rs <-> main.rs <-> scribe-test daemon.rs/ipc_fixtures.rs): only the per-session metadata slice was examined.

Beads check was a grep of .beads/interactions.jsonl; the issue database itself was not queried.
