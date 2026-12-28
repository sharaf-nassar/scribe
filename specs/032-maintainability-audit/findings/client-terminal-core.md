# Audit findings: client-terminal-core

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Bin-side (crate::): terminal.rs owns the display model. DisplayOnlyTerminal = alacritty Term<VoidListener> + vte Processor + Arc<Content> snapshot + content_revision + SelectionState + PaneUrlCache + LiveImageScene + split-scroll gate. PaneGrid wraps it in two locks: Mutex<PaneStream> (SyncFrameQueue + terminal, held for a parse) and Mutex<Publication> (Arc<PaneFrame> projection + pending ViewEdits); order is stream->published, reverse only via try_lock. PaneGrids = HashMap<SessionId, Arc<PaneGrid>>. terminal_element.rs is paint only: TerminalElement (Content + font/colors + overlay inputs), PaneContentView (cached base layer keyed by row Arc identity), cell_at hit test. pane_shell.rs is layout, not grid: one WorkspaceTree entity plus per-tab PaneTree entities in parallel HashMaps keyed by tab SessionId / WorkspaceId.

Lib-side (scribe_client::): selection.rs (SelectionPoint{row:i32}, SelectionState, extract_text, viewport_spans), smart_selection.rs, url_detect.rs (grid scan + OS opener process handling), search.rs (server-match projection, find overlay view, unused local TerminalSearch), split_scroll.rs (pin sizing), vi_mode.rs (thin wrappers), scrollbar.rs (pure geometry + CommandMark{abs_pos}), preedit.rs (IME state, abs-row anchor), keybindings.rs (Bindings struct, LayoutAction, match tables), input.rs (thin GPUI adapter over scribe-remote-core keyboard), mouse_reporting/mouse_state/paste/clipboard (pure encoders/gates).

Four row coordinate spaces travel as bare ints: viewport row (usize), alacritty grid Line (i32, 0 = live-screen top), 'absolute' scrollback row (usize from oldest surviving line), and display_offset. Conversions are re-derived per call site; only terminal.rs knows about the split-scroll pin.

## term-grid-change-chokepoint-1: Selection/anchor validity is re-enforced by hand at each Term mutation site; resize skips it and copy can index out of bounds

- **Lane:** stability (3 invariants in conventions (plus 5 swallowed/half-applied state))
- **Reviewer verdict:** Confirmed; value 4/5; effort S; regression risk low
- **Auditor scores:** Severity 4/5, Likelihood 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/terminal.rs:581-588 (DisplayOnlyTerminal::resize: bumps revision, never clears selection)`
- `crates/scribe-client/src/terminal.rs:358-369 (advance_output: the only redraw-driven clear, skipped while selection_dragging)`
- `crates/scribe-client/src/terminal.rs:392-410 (rebuild: reshape relies on advance_output to clear)`
- `crates/scribe-client/src/terminal.rs:433-441 (flush_parser_sync_timeout: applies buffered bytes, no clear, no revision bump)`
- `crates/scribe-client/src/terminal.rs:532-561 (apply_image_grid_effect: scrolls grid rows, no clear, no bump)`
- `crates/scribe-client/src/terminal.rs:656-670 (trim_history_without_publish: clears, no revision bump)`
- `crates/scribe-client/src/selection.rs:132-171 (extract_text: unclamped Line/Column indexing)`
- `crates/scribe-client/src/selection.rs:282-284 (read_cell: term.grid()[line][col])`
- `crates/scribe-client/src/main.rs:5552-5558 (selection_copy_text)`
- `crates/scribe-client/src/main.rs:5862-5877 (finish_selection copy-on-select)`

**Evidence**

SelectionState stores raw alacritty Line/Column ints and every read indexes the live Term. Eight methods mutate self.term and each applies a different subset of {bump content_revision, clear selection, mark stale}: advance_output does all three; resize bumps but does not clear; the parser-sync timeout flush and image grid effects do neither; trim clears but does not bump. After a column shrink a surviving selection keeps its old end column (a triple-click line selection ends at the old last column). extract_text then calls read_cell_char with Column >= columns, and the pinned fork's Row::index is `&self.inner[index.0]` (alacritty_terminal grid/row.rs:193-199), a Vec out-of-bounds panic, taken under the PaneStream mutex on the GPUI thread. Upstream alacritty drops its own selection on a column change for this reason (term/mod.rs:680-682). Receipt: commit 9d7f8105 fixed the same class for repaint and trim only ('a selection stored an absolute grid line, which is a ring-buffer position rather than a content identity'); lat.md/client.md:921 documents advance_output and trim_history as the two guards and does not mention resize. Not run: established by reading only.

**Why it matters**

Two trigger paths. (a) Select to the last column, shrink the pane (window resize, split, zoom-in), press Copy before the server's ScreenSnapshot rebuild clears the selection; the window is one IPC round trip normally and as long as the outage during a server handoff or reconnect. (b) A reshaping Rebuild lands while a drag is live (CI band or pinned board appearing, tiling WM relayout): selection_dragging suppresses the clear, and release runs copy-on-select through extract_text. Row overflow goes through Storage::compute_index, whose bounds are debug_assert only, so release builds read a wrong row or panic. Separately, any new Term-mutating method must remember three side effects that live in three different places.

**What the auditor ruled out**

Searched main.rs for every clear_selection caller: only the IME commit (3588) and typed-key path (13902); nothing on resize. PaneFrame::capture -> viewport_spans clamps, so painting is safe; only the text-extraction path is exposed. smart_selection's LogicalLine::collect already range-checks rows, showing the hazard was known locally. No test covers selection plus resize (tests at terminal.rs:2071 and 2105 cover repaint and trim). Not in specs/017 or .beads.

**Proposed change**

1) In terminal.rs add a private `enum GridChange { Rewritten, Reshaped, RowsDropped }` and `fn grid_changed(&mut self, change: GridChange)` that bumps content_revision, sets content_stale, and applies the selection policy (Rewritten: clear unless selection_dragging; Reshaped/RowsDropped: always clear). Call it from advance_output, resize, rebuild's reshape branch, trim_history_without_publish, flush_parser_sync_timeout and the Scroll arm of apply_image_grid_effect, replacing the scattered bump/clear lines. 2) Make extract_text total: clamp the normalized range to topmost_line..=bottommost_line and columns-1 at entry, as DisplayOnlyTerminal::read_row already does. 3) Fold the duplicated tail of apply_image_live/apply_image_replay (terminal.rs:487-499 == 511-523) into one helper that goes through grid_changed.

**Pinned by**

Existing: a_repaint_clears_a_selection_but_not_a_live_drag, a_scrollback_trim_drops_a_selection_it_can_no_longer_address, content_revision_bumps_for_feed_scroll_and_resize, content_anchor_round_trips_until_the_content_revision_changes, parser_sync_update_flushes_after_expiry (all terminal.rs tests). New: a_resize_drops_a_selection_it_can_no_longer_address (select a full 40-col line, resize to 20, selection_text() is None without panic) and a_parser_sync_timeout_clears_a_selection.

**Enables / depends on**

Prerequisite for any content-tracking selection; pairs with grid-access-dup-1 (the clamp lives in one accessor).

**Reviewer: what was re-checked**

Re-read crates/scribe-client/src/terminal.rs:358-369 (advance_output clears only when needs_redraw && !selection_dragging), 392-410 (rebuild resizes, bumps, then relies on advance_output), 433-441 (flush_parser_sync_timeout: stop_sync + make_content, no clear, no bump), 532-561 (image Scroll effect calls grid_mut().scroll_up/down directly), 581-588 (resize: term.resize + bump + make_content, no selection.clear), 656-670 (trim clears, no bump). selection.rs:132-171 extract_text walks lo.col..=hi.col with no clamp and reads through read_cell at 282-284 (`&term.grid()[line][col]`). In the pinned fork (/root/.cargo/git/checkouts/alacritty-20195d12a03fa0c5/4c12966/alacritty_terminal/src) grid/row.rs:193-199 is `&self.inner[index.0]`, Row::shrink (row.rs:71-87) does `self.inner.split_off(columns)`, so a selection end column kept from before a column shrink is a real Vec out-of-bounds panic; grid/storage.rs:220-234 compute_index has only debug_asserts for rows. Upstream Term::resize drops its own selection on a column change (term/mod.rs:680-682), but Scribe uses its own SelectionState, which resize never touches. main.rs: only clear_selection callers are 3588 and 13902; resize goes main.rs:8466 -> PaneGrid::resize -> ViewEdits::apply (terminal.rs:1388-1392) with no clear. Copy paths main.rs:5552-5553 and 5868 call selection_text() under PaneGrid::with_stream (stream mutex held). copy_on_select defaults true (scribe-common config.rs:669), so trigger (b) (reshaping rebuild during a live drag, then release) is on the default path. Paint is safe: viewport_spans clamps (selection.rs:343-347). Commit 9d7f8105 and lat.md/client.md:921 match the description. Not in specs/017, specs/022 or .beads/interactions.jsonl. No test covers selection + resize.

**Reviewer: corrections**

Minor only. advance_output bumps content_revision for any non-empty bytes even when a synchronized update absorbs them all, so the sync-timeout flush's missing bump means an anchor taken between absorb and flush stays valid across the visible change. In shared-grid mode the local resize is skipped (main.rs:8409), so trigger (a) does not apply there. Consequence is a client-window crash plus a poisoned pane mutex; sessions live on the server, so severity 3-4 rather than session loss.

**Reviewer: assessment of the proposal**

Would work. The two-line core (selection.clear() in resize() and in rebuild's reshape branch) plus a clamp at the top of extract_text removes the panic by itself and is the smallest change with most of the payoff; the GridChange enum is a reasonable but optional consolidation. Watch-outs: (1) 'Reshaped: always clear' kills a live drag on a mid-drag rebuild; extend_selection then no-ops (drag_to returns on range None), which is acceptable but is a visible behaviour change. (2) Moving the revision bump from 'non-empty bytes' to 'grid changed' alters ContentAnchor invalidation timing; keep the existing bump-on-bytes and only add bumps (trim, sync flush, image scroll) so content_revision_bumps_for_feed_scroll_and_resize and content_anchor_round_trips_until_the_content_revision_changes still hold. (3) Clamp rows as well as columns in extract_text; word_bounds_at/line_bounds_at take unclamped rows too. Folding the duplicated tail of apply_image_live/apply_image_replay (487-499 == 511-523, verified identical) is safe.

## viewport-coordinate-map-1: Viewport-row <-> grid-line mapping is re-derived at ~12 sites from bare ints; only two know about the split-scroll pin

- **Lane:** maintainability (3 invariants in conventions / raw ints for coordinate spaces)
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 3/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/terminal.rs:1061-1070 (grid_line_for_viewport_row: pin-aware forward map)`
- `crates/scribe-client/src/terminal.rs:1134-1147 (make_content: second copy of the same forward map)`
- `crates/scribe-client/src/terminal.rs:976-981 (selection_spans -> viewport_spans with plain display_offset)`
- `crates/scribe-client/src/terminal.rs:1018-1040 (link_at: plain offset, returns None inside the pin)`
- `crates/scribe-client/src/terminal.rs:1208-1215 (viewport_vi_cursor)`
- `crates/scribe-client/src/selection.rs:320-350 (viewport_spans: pin-unaware inverse)`
- `crates/scribe-client/src/search.rs:863-877 (FindOverlayView::highlights: rebases by display_offset only)`
- `crates/scribe-client/src/search.rs:320-344 (scroll_delta_to_current_match)`
- `crates/scribe-client/src/url_detect.rs:254-294 (scan_visible_urls: its own row - display_offset)`
- `crates/scribe-client/src/preedit.rs:152-156 (compute_overlay: display_offset > 0 => None)`
- `crates/scribe-client/src/main.rs:12731-12741 (find_highlights passes content.display_offset)`
- `crates/scribe-client/src/selection.rs:126-127, crates/scribe-client/src/vi_mode.rs:34-35, crates/scribe-client/src/search.rs:35-39, crates/scribe-client/src/terminal.rs:129-136 (docs: 'absolute' used for two different spaces)`

**Evidence**

A pointer press is lowered through selection_point -> grid_line_for_viewport_row, which maps pinned rows to live rows around the cursor. The highlight is projected back by viewport_spans(range, display_offset, ...), which knows nothing about the pin. Worked on the fixture of split_scroll_pins_live_rows_under_scrollback (20x8, offset 4, pin_rows 5): double-clicking viewport row 3 (showing l08, Line 3) copies 'l08' but paints the highlight at row 3+4 = 7 (showing l12); clicking row 7 paints nothing. Find highlights have the same shape (hit.row + offset), and the IME preedit is suppressed whenever display_offset > 0, which is always true in the pin whose purpose is composing while scrolled. The docs disagree on vocabulary: selection.rs and vi_mode.rs call Line space 'absolute ... 0 = viewport top' (it is live-screen top), terminal.rs calls the oldest-line-relative usize 'absolute'. Receipts: fa7071f1 (find matches were live-relative but projected as viewport rows), b9028ae2 (viewport lost across rebuilds), 9d7f8105. terminal.rs 18 commits / 5 fixes, search.rs 12 / 6, url_detect.rs 15 / 7 since July.

**Why it matters**

Any feature that adds a second region to the viewport (the pin today, the mirror's history rows, a future sticky prompt) or a new overlay has to re-derive the conversion and re-decide pin behaviour at each projection site, with nothing in the types to say which space an i32/usize row is in. The selection, find and IME mismatches inside the pin are what that has already cost. scroll_pin is opt-in (default false, config.rs:973), which limits user exposure, not the change cost.

**What the auditor ruled out**

link_at's pin bail-out is documented in its doc comment and lat.md, so I do not count it as a bug. preedit's hide-while-scrolled is tested (overlay_hidden_while_scrolled_into_scrollback) for plain scroll; the pin case is not discussed anywhere. No test selects or searches inside the pin (terminal.rs tests 2003-2026 only assert row text). lat.md/client.md:305 describes the pin as 'expressed in the snapshot itself', i.e. Content already carries display_offset and pin_rows; only the mapping function is missing.

**Proposed change**

Add lib module crates/scribe-client/src/viewport.rs with `struct ViewportMap { rows, display_offset, pin_rows, first_pin_line: i32, history }` and `line_at(row) -> i32`, `rows_showing(line) -> impl Iterator<Item = usize>` (0, 1 or 2 rows), `abs_at(row)`, `row_of_abs(abs)`. Steps: (1) module plus unit tests including a pinned case; (2) build it once in make_content, store it on Content, and make make_content and grid_line_for_viewport_row call line_at; (3) change viewport_spans and FindOverlayView::highlights to take &ViewportMap and use rows_showing; give compute_overlay the map instead of the display_offset test; (4) optional follow-up: newtype GridLine(i32)/AbsRow(usize) on SelectionPoint.row, ServerMatch projection and CommandMark.abs_pos, and correct the four doc sites. A new lib module imported by main.rs is reachable, so tools/check-reachability.sh needs no baseline entry.

**Pinned by**

Existing: split_scroll_pins_live_rows_under_scrollback, smart_selection_resolves_through_the_scrolled_viewport, link_lookup_follows_the_scrolled_viewport (terminal.rs); selection_projects_one_span_per_visible_row, scrollback_selection_moves_with_the_display_offset (selection.rs); scrollback_matches_are_projected_off_the_viewport, cycling_a_scrollback_match_reveals_and_highlights_it (search.rs). New characterization: a_selection_inside_the_pin_highlights_the_row_it_copies. Behaviour is unchanged outside the pin.

**Enables / depends on**

Makes url_detect pin-aware later; gives abs-row-saturation-drift-1 a single place to define a stable row.

**Reviewer: what was re-checked**

Re-derived the worked example against terminal.rs:2003-2026 (20x8, 12 lines, offset 4, pin_rows 5): grid_line_for_viewport_row (1061-1070) maps viewport row 3 to Line 7-4+0 = 3 (l08), while selection_spans (976-981) calls viewport_spans(range, display_offset, ...) and selection.rs:333-347 computes screen = 3 + 4 = 7, the row showing l12; a click on row 7 gives Line 7 -> screen 11 >= 8, nothing painted. make_content repeats the forward map inline (terminal.rs:1134-1147). FindOverlayView::highlights (search.rs:863-877) rebases by display_offset only, called from main.rs:12729-12741 with content.display_offset. preedit.rs:152-156 returns None whenever display_offset > 0, and terminal_element.rs:1188-1196 passes the raw placement.display_offset, so the composition overlay is hidden in the pin although viewport_shell_cursor (terminal.rs:1193-1195) deliberately shows the live cursor there. url_detect.rs:263-294 has its own row - display_offset; link_at's pin bail-out is documented at terminal.rs:1011-1016. Doc vocabulary conflict confirmed: selection.rs:126-127, vi_mode.rs:34-35 and search.rs:35-39 say 'absolute ... row 0 = viewport top', terminal.rs:129-136 uses 'absolute' for oldest-line-relative usize. lat.md/client.md:4581 (legacy design) states selections must remain visible in both halves of split-scroll, so the GPUI behaviour is a regression against documented intent, not a decision. scroll_pin defaults false (scribe-common config.rs:972-973). Churn figures match churn.txt/fix-density.txt (terminal 18/5, search 12/6, url_detect 15/7); fa7071f1 and b9028ae2 exist with the stated subjects. Not tracked in specs/017, 022 or .beads.

**Reviewer: corrections**

'Only two know about the pin' undercounts: viewport_shell_cursor (terminal.rs:1174-1204) and viewport_vi_cursor (1208-1215, row < top_rows) are also pin-aware, and link_at bails explicitly. The site count is nearer 10 than 12 once doc-only entries are separated. The wrong highlight also works in the other direction: a selection or find match in scrollback lines that the plain offset maps onto rows >= top_rows is painted over pinned rows showing different content.

**Reviewer: assessment of the proposal**

Would work and is not speculative, since three concrete mismatches exist today. A smaller version captures most of it without a new module: DisplayOnlyTerminal::selection_spans can iterate viewport rows and call the existing grid_line_for_viewport_row per row (private, no API change), and Content can carry first_pin_line plus a line_at(row) method so FindOverlayView::highlights and compute_overlay stop re-deriving. Whichever form is chosen, make_content must call the same function or the two forward maps stay duplicated. Step 4 (GridLine/AbsRow newtypes across SelectionPoint, ServerMatch, CommandMark) touches many signatures in lib modules with low churn; keep it optional. Hidden coupling: PreeditGeometry is a pub lib struct with its own tests (overlay_hidden_while_scrolled_into_scrollback must stay true for the non-pin case); viewport_spans is pub and pinned by selection.rs tests, so add a new function or parameter rather than change semantics; split-scroll forces full row rereads in make_content (same_viewport requires pin_rows == 0), so no damage-tracking interaction. A new lib module reached from terminal.rs satisfies the per-module reachability ratchet. IME and highlight changes inside the pin need a visual check; unit tests alone do not cover paint.

## abs-row-saturation-drift-1: 'Absolute row' anchors drift once the client scrollback ring is full; prompt marks are only shifted on TrimScrollback

- **Lane:** stability (3 invariants in conventions)
- **Reviewer verdict:** Confirmed; value 3/5; effort L; regression risk medium
- **Auditor scores:** Severity 2/5, Likelihood 4/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/terminal.rs:692-694 (viewport_top_abs = history_size - display_offset)`
- `crates/scribe-client/src/terminal.rs:701-708 (prompt_anchor)`
- `crates/scribe-client/src/terminal.rs:736-748 (scroll_to_abs)`
- `crates/scribe-client/src/terminal.rs:315-319 (ring capacity = alacritty Config::default, 10,000)`
- `crates/scribe-client/src/session_lifecycle.rs:238-257 (PromptMarks::record: abs_pos = history + cursor_row; prune only above history + screen_lines)`
- `crates/scribe-client/src/session_lifecycle.rs:172-190 (shift_absolute_marks_after_trim)`
- `crates/scribe-client/src/main.rs:18497-18500 (PaneOp::TrimScrollback: the only caller that shifts marks)`
- `crates/scribe-client/src/main.rs:4528-4550 (prompt jump compares marks against viewport_top_abs)`
- `crates/scribe-client/src/scrollbar.rs:62-73 and 547-584 (CommandMark.abs_pos called 'the stable identifier'; tick ratio = abs_pos / (history + screen))`

**Evidence**

Absolute rows count from the oldest surviving scrollback line. That origin moves in two ways; only one is handled. A server TrimScrollback is measured and subtracted from every mark. Natural eviction is not: when history_size has reached the ring capacity, Grid::scroll_up calls increase_scroll_limit with min(count, max - history) = 0 and just rotates (alacritty_terminal grid/mod.rs:252-289, 175-180), so history_size stays constant while every line's absolute index drops by one per scrolled line. No code path observes that. Consequences after a session passes 10,000 lines: existing marks point one row further below their command for every later line; new marks are all recorded at about 10,000 + cursor_row; the prune `abs_pos <= history + screen_lines` never fires, so the Vec grows without bound. lat.md/client.md:4429 states the intent ('or natural overflow at the configured scrollback_lines cap — surviving rows shift down') but names only the trim handler. Not run: established by reading.

**Why it matters**

Any shell tab that accumulates more than 10,000 lines (a day of build output) has prompt_jump_up/down and jump_to_failure landing on unrelated rows and scrollbar command ticks stacked or misplaced. The same unstable origin underlies ContentAnchor.abs_row and the IME anchor, where it is masked by short lifetimes and the revision guard.

**What the auditor ruled out**

Grepped session_lifecycle.rs, terminal.rs, sync_frames.rs and main.rs for overflow/evict/saturation handling: none. PromptMarks tests (trim_shifts_and_drops_absolute_marks, 'Evicted anchors are pruned') cover only trim and a history shrink. tests/e2e/visual/prompt-marks.sh is the only E2E; nothing drives more than 10k lines. rebuild's viewport restore (terminal.rs:393-406) subtracts old - new history explicitly, so it is correct. Not in specs/017 or .beads.

**Proposed change**

Give DisplayOnlyTerminal a monotone `evicted_rows: u64` and report the per-burst delta so the drain can call the existing PromptMarks::on_trim. The count is obtainable without forking: Term.selection is a public field that alacritty rotates with content, unclamped when the scroll region starts at line 0 (term/mod.rs:778, selection.rs:137-169). Plant a single-cell sentinel at Line(0) before output_processor.advance, read its line afterwards: pushed = -line, evicted = pushed - (history_after - history_before); a sentinel cleared by RIS/resize means 'unknown', in which case drop the session's marks rather than keep stale ones. Step order: (1) evicted counter plus unit test feeding > capacity lines; (2) FeedOutputResult gains rows_evicted, apply_pane_op(PaneOp::Output) forwards it to on_trim; (3) fix the CommandMark doc. The sentinel approach needs a short spike to confirm behaviour with partial scroll regions.

**Pinned by**

Existing: prompt_marks_anchor_and_scroll_in_absolute_rows, scrollback_trim_drops_rows_and_shifts_marks (terminal.rs), trim_shifts_and_drops_absolute_marks (session_lifecycle.rs). New: marks_follow_their_rows_after_the_ring_saturates (small ring via a test-only capacity, feed capacity + N lines, assert the mark's row text).

**Enables / depends on**

The same evicted counter would let a selection survive scrolling instead of being cleared on every repaint. Needs client-scrollback-capacity-1 so the ring capacity is injectable in tests.

**Reviewer: what was re-checked**

Fork grid/mod.rs:175-180 increase_scroll_limit takes min(count, max_scroll_limit - history_size) and scroll_up (252-289) rotates the ring regardless, so once history_size == capacity every scrolled line lowers each surviving line's oldest-relative index while history_size stays constant. Client side: viewport_top_abs = history_size - display_offset (terminal.rs:692-694), prompt_anchor (701-708), PromptMarks::record stores abs_pos = history + cursor_row and prunes only abs_pos > history + screen_lines (session_lifecycle.rs:238-257), shift_absolute_marks_after_trim is reached only via on_trim (172-190, 272-278), whose single production caller is apply_trim_scrollback from PaneOp::TrimScrollback (main.rs:18497-18500, 18543-18547). Grep of main.rs shows prompt_marks touched only at 4529 (jump), 18543 (trim), 18571 (record), 19752 (forget). So at saturation old marks drift, new marks all land at ~capacity + cursor_row, the prune never fires and the Vec grows one entry per prompt. lat.md/client.md:4429 names natural overflow as a case where 'surviving rows shift down' but only the trim handler exists. Ring capacity is alacritty's default 10,000 (terminal.rs:317-318; fork term/mod.rs:359). Scrollbar ticks use abs_pos / (history + screen) (scrollbar.rs:558-578). Not tracked in specs/017, 022 or .beads. Established by reading, not run.

**Reviewer: corrections**

There is a further unhandled origin shift the finding calls correct: PaneOp::Rebuild (main.rs:18463-18477) calls stream.rebuild, which may trim and reflow, and never forwards the dropped count or touches prompt_marks; rebuild's subtraction (terminal.rs:403-406) fixes only the viewport. So marks are adjusted on one of three paths (server trim), not one of two. The unbounded growth is one 16-byte CommandMark per prompt: real but slow; the user-visible cost is wrong jump targets and ticks stacked at the bottom of the track. shift_absolute_marks_after_trim is documented as a byte-for-byte port, so this likely predates the GPUI client.

**Reviewer: assessment of the proposal**

The mechanism needs fixing but the sentinel design is fragile and I would not adopt it as written. Term.selection is rotated only in scroll_up_relative/scroll_down_relative (fork term/mod.rs:778), and is dropped by any erase that intersects it (term/mod.rs:1657, 1773, 1786, 1803, 1811), by alt-screen swap (733), by reset (1847) and by a column resize (682). A sentinel at Line(0) is therefore lost on every `clear`, ED 2, EL on the top row or TUI repaint, and the proposed 'unknown -> drop the session's marks' fallback would wipe marks in ordinary shell use. It also misses image-driven scrolls, which call grid_mut().scroll_up directly (terminal.rs:549) and bypass the selection rotation. A more robust candidate to spike: give the client ring headroom above the logical cap and, after each advance, call the existing trim_history_without_publish(cap) when history exceeds it, feeding the returned drop count to the existing on_trim; eviction then becomes an observed trim, with 'history reached cap + headroom inside one burst' as the only unknown case. That reuses tested code paths (scrollback_trim_drops_rows_and_shifts_marks) but adds work to the output hot path and needs measuring. Either design needs FeedOutputResult or the drain to carry a row count, and should also forward rebuild's dropped rows. Depends on client-scrollback-capacity-1 for a small test ring.

## client-scrollback-capacity-1: Client display ring is hard-wired to alacritty's 10,000-line default; terminal.scrollback_lines only reaches the server

- **Lane:** stability (1 duplicated source of truth (config default known in two places))
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 2/5, Likelihood 3/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/terminal.rs:315-319 (DisplayOnlyTerminal::new: Config { kitty_keyboard, osc52, ..Config::default() })`
- `crates/scribe-client/src/terminal.rs:656-664 (trim regrows to self.scrollback_lines, the same default)`
- `crates/scribe-client/src/main.rs:16538 (PaneGrids::new(COLUMNS, ROWS): no config passed)`
- `crates/scribe-common/src/config.rs:1116-1117 and 1234-1236 (terminal.scrollback_lines, default 10_000)`
- `crates/scribe-server/src/session_manager.rs:104-106 (build_term_config: scrolling_history = scrollback_lines)`
- `crates/scribe-server/src/config.rs:83-91 (server clamp to 100,000)`
- `crates/scribe-client/src/settings/model.rs:348 (settings stepper allows up to 1,000,000)`
- `crates/scribe-client/src/search.rs:338-343 (scroll target clamped to the client's history_size)`

**Evidence**

The server builds each session Term with the configured scrollback_lines. The client's display Term takes alacritty's built-in default, and no other code in scribe-client reads terminal.scrollback_lines for the grid (grep: only settings apply/model/values). The two agree today only because both literals happen to be 10,000. With scrollback_lines = 50,000 the server keeps and searches 50k rows, the client can display the newest 10k, and the find overlay reports n/m matches whose rows below -10,000 cannot be scrolled to (scroll_delta_to_current_match clamps to history_size, and highlights drop off-viewport rows). With scrollback_lines = 1,000 the client shows up to 10k rows live, then drops to the server's count at the next rebuild.

**Why it matters**

A documented, UI-exposed config key is silently ineffective on the half of the system the user looks at; changing either default breaks the coincidence. A config hot-reload changes the server ring only.

**What the auditor ruled out**

Searched lat.md (client.md, common.md, server.md) for a stated decision to cap the client ring: none; lat.md/server.md:996 only mentions the default. Checked rebuild/attach: the client replays the server's ANSI into its own ring and trims to min(kept_rows, own cap) (terminal.rs:656-664), so nothing enlarges the ring. Not in specs/017 or .beads. Not run.

**Proposed change**

Thread the value: PaneGrids::new(columns, lines, scrollback_lines) -> PaneGrid::new -> DisplayOnlyTerminal::new(columns, lines, scrollback_lines) sets Config.scrolling_history and self.scrollback_lines; main.rs passes config.terminal.scrollback_lines clamped by a shared constant (move MAX_SCROLLBACK_LINES from scribe-server/src/config.rs into scribe-common so the settings stepper bound, server clamp and client use one number). On config reload, add a ViewEdits field that calls grid.update_history(new) on live panes.

**Pinned by**

New test: display_ring_honours_configured_scrollback (construct with 50 lines, feed 200, assert history_size == 50; and with 20_000, assert it can exceed 10_000). Existing trim tests (scrollback_trim_drops_rows_and_shifts_marks) pin the regrow path.

**Enables / depends on**

Lets tests build a small ring, which abs-row-saturation-drift-1 needs.

**Reviewer: what was re-checked**

terminal.rs:315-319 builds the display Term with `Config { kitty_keyboard: true, osc52: Osc52::Disabled, ..Config::default() }` and stores config.scrolling_history (fork default 10000, term/mod.rs:359) as self.scrollback_lines; trim regrows to that same value (656-664). PaneGrids::new(COLUMNS, ROWS) at main.rs:16538 and PaneGrids::pane (terminal.rs:1647-1652) pass no config. Grep for scrollback_lines across crates/scribe-client finds only settings/values.rs:135, model.rs:348 (stepper 0..1,000,000) and apply.rs:370-372; nothing reaches the grid. Server: build_term_config sets scrolling_history = scrollback_lines (session_manager.rs:104-106), clamps to MAX_SCROLLBACK_LINES = 100_000 (scribe-server/src/config.rs:11, 83-91) and applies reloads live to sessions (ipc_server.rs:11642-11645, 11743-11744). scribe-common default is 10_000 (config.rs:1116-1117, 1234). scroll_delta_to_current_match clamps to the client's history_size (search.rs:338-343; main.rs:12712-12715 passes terminal.history_size()). No statement in lat.md, docs/ or specs/ that the client ring is intentionally fixed; lat.md/client.md:4429 speaks of 'the configured scrollback_lines cap' as if the client honoured it. README.md:128 documents the key. Not tracked in specs/017, 022 or .beads.

**Reviewer: corrections**

The settings stepper ceiling (1,000,000) also disagrees with the server clamp (100,000), a second mismatch on the same key. 'Config default known in two places' is really three numbers: scribe-common default, server clamp, and the fork default the client inherits.

**Reviewer: assessment of the proposal**

Would work and is small. Details the proposal skips: PaneGrids creates panes lazily (terminal.rs:1647-1652), so the capacity must be stored on PaneGrids and be updatable, not only passed to new(); main.rs:16538 runs at window construction, so confirm the loaded config is in scope there. On a live shrink, update_history drops rows, so route it through trim_history and forward the count to PromptMarks::on_trim, and clear the selection (the existing trim path does both halves if reused). Setting scrolling_history on the client Term also affects Term::set_options/alt-grid sizing only through update_history, so no other coupling. buffer_rows (terminal.rs:813-819) reads the whole ring for a tab mirror; at 100k rows that is a larger copy, worth a note. About 10 test call sites of PaneGrids::new/DisplayOnlyTerminal::new need a default-capacity constructor to avoid churn. Moving MAX_SCROLLBACK_LINES to scribe-common is fine (private const today, no ratchet reads it). Behaviour changes for users with a non-default value, which is the point.

## pane-shell-per-tab-maps-1: PaneShell keeps each tab's tree, region and focused pane in three parallel HashMaps that seven sites must update together

- **Lane:** maintainability (2 god-type sub-state / 3 invariants in conventions)
- **Reviewer verdict:** Partially confirmed; value 2/5; effort M; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 3/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/pane_shell.rs:270-308 (PaneShell: trees, tab_regions, shown_tabs, focused)`
- `crates/scribe-client/src/pane_shell.rs:177-196 (TabTrees: the same four tables again, for rebuilds)`
- `crates/scribe-client/src/pane_shell.rs:804-824 (drop_closed_tab_trees: three removes + shown_tabs.retain)`
- `crates/scribe-client/src/pane_shell.rs:893-912 (assign_session: three inserts)`
- `crates/scribe-client/src/pane_shell.rs:1048-1072 (ensure_tab_tree: inline placeholder re-key that does not touch shown_tabs)`
- `crates/scribe-client/src/pane_shell.rs:1075-1080 (install_tab_trees)`
- `crates/scribe-client/src/pane_shell.rs:1083-1098 (rekey_tab: the second re-key implementation, which does touch shown_tabs)`
- `crates/scribe-client/src/pane_shell.rs:1163-1216 (retire_pane: three removes)`
- `crates/scribe-client/src/pane_shell.rs:774-796 (sync_tabs: shown_tabs.retain as a repair pass)`

**Evidence**

The invariant 'every key of trees has an entry in tab_regions and focused, and shown_tabs only names such keys' is kept by hand. Counted exhaustively: 7 sites write at least two of the three per-tab maps together (TabTrees::insert, drop_closed_tab_trees, assign_session, ensure_tab_tree, install_tab_trees, rekey_tab, retire_pane); there are two separate re-key implementations with different coverage of shown_tabs; and two `shown_tabs.retain(...)` passes exist purely to drop entries the other maps no longer back (lines 793 and 822). The file is the highest-churn in this scope: 34 commits, 9 fix commits since July; co-changes with main.rs 16 times. The per-tab model itself arrived in a fix (f58fe9b2).

**Why it matters**

Each new per-tab fact (b53248ee tab-subtree moves and 3dc9cdca project grouping are recent examples of work in this area) means another parallel map or another field in every one of the seven sites, and a missed site compiles. The retain passes hide such misses instead of failing.

**What the auditor ruled out**

Read the module doc (lines 1-29) and lat.md/client.md:653-699: they describe tabs owning trees but not why the storage is split; TabTrees' own doc (172-176) says the four tables 'travel as one value', i.e. the grouping is already acknowledged for rebuilds. I found no current bug: ensure_tab_tree's stale shown_tabs entry is repaired by sync_tabs in the same call. Region-level 'which tab is shown' is also held by TabSessions (tab_session.rs, outside my scope), so shown_tabs may be a deliberate cache; I leave that alone.

**Proposed change**

Introduce `struct TabPanes { tree: Entity<PaneTree>, region: WorkspaceId, focused: PaneId }` and replace trees/tab_regions/focused with `tabs: HashMap<SessionId, TabPanes>` (TabTrees becomes `{ tabs, shown_tabs }`). rekey_tab becomes remove + insert of one entry and ensure_tab_tree calls it; drop/retire become one remove. Keep shown_tabs as is. Step order: add the struct and accessor helpers (tree_of, region_of_tab, focused_of), convert readers, then writers, then delete the old maps. Private to the module, so no API widens.

**Pinned by**

pane_shell.rs tests: a_pane_split_never_adds_a_strip_tab, tab_switch_swaps_the_whole_per_tab_tree, a_tab_re_anchors_onto_its_surviving_split, replayed_workspace_regains_its_project_root, pruning_keeps_a_live_active_split_tab_at_its_reported_index, authoritative_tab_subtree_adoption_preserves_tree_order_active_tabs_and_focus.

**Reviewer: what was re-checked**

Structure confirmed: PaneShell (pane_shell.rs:270-308) and TabTrees (177-196) each hold trees/tab_regions/shown_tabs/focused. I counted the same seven multi-map write sites: TabTrees::insert 193-195, drop_closed_tab_trees 818-820, assign_session 906-909, ensure_tab_tree 1057-1070, install_tab_trees 1076-1079, rekey_tab 1084-1092, retire_pane 1199-1201. Two re-key implementations confirmed: ensure_tab_tree's inline one does not touch shown_tabs and overwrites the region with the passed workspace_id; rekey_tab updates shown_tabs and preserves the old region. The two retain passes are at 793 and 822. No bug found, as the auditor says. What does not hold is the exposure receipt. `git log -G'tab_regions|shown_tabs' -- pane_shell.rs` returns exactly one commit, f58fe9b2 (2026-08-26), which introduced the model. Of the 12 commits to the file since then, only 7b931f7c touched any of the four maps, adding one read of self.focused. b53248ee (cited as recent work in this area) added 115 lines with zero references to these maps or TabTrees; 3dc9cdca's only match is focused_workspace_id. The 34-commit/9-fix figure is file-level churn, most of it before the per-tab model existed or in unrelated parts of the file.

**Reviewer: corrections**

Exposure should be 1-2, not 4: the cluster has been write-stable for four months and no later feature added a parallel map or edited the seven sites. The claim that each new per-tab fact means another map in every site is not supported by history; the two cited commits did not do that. Line 437 (tab_regions.values_mut during a workspace id rename) is an eighth write site of a single map that a TabPanes struct would also have to cover.

**Reviewer: assessment of the proposal**

The refactor is feasible: tests in the module (from line 1946) never touch the four fields directly, so they would keep compiling, and the maps are private. But by the rubric this is a behaviour-preserving rewrite of stable code with no defect, at medium risk in restore/reconnect paths that are mainly exercised by E2E. Subtle semantics a merged map would change: `focused.entry(tab).or_insert(..)` at 909 and 1068 tolerate a pre-existing focus entry without a tree, and ensure_tab_tree removes the placeholder's region and focus even when `trees.remove(&placeholder)?` yields None. A much smaller step keeps most of the benefit: have ensure_tab_tree call rekey_tab (one re-key implementation), taking care that rekey_tab preserves the old region while the inline version sets workspace_id, and that sync_tabs' `changed` result stays true. Defer TabPanes until a feature actually needs a fourth per-tab fact.

## keybinding-action-table-1: One bindable action is declared in about eleven places across six files, three of them string-keyed

- **Lane:** maintainability (1 change amplification / parallel tables over one enum)
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 2/5, confidence 4/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/keybindings.rs:53-128 (Bindings: one field per action)`
- `crates/scribe-client/src/keybindings.rs:314-392 (Bindings::parse: one line per field)`
- `crates/scribe-client/src/keybindings.rs:411-470 (enum LayoutAction)`
- `crates/scribe-client/src/keybindings.rs:667-761 (four BindingAction tables + terminal shortcut table at 635-660)`
- `crates/scribe-client/src/settings/model.rs:160-175 (keybinding_actions: string list)`
- `crates/scribe-client/src/settings/apply.rs:845-860 (apply_keybinding_tab_actions: "name" => kb.field)`
- `crates/scribe-client/src/settings/window.rs:8697-8712 (tab_keybinding: string category predicate)`
- `crates/scribe-client/src/main.rs:4304-4330 (LayoutAction dispatch, exhaustive)`
- `crates/scribe-common/src/config.rs:1293-1294, 1402, 1536 (field, Default, default fn)`

**Evidence**

Tracing new_pi_tab: config.rs field + Default entry + default fn; keybindings.rs Bindings field + parse line + LayoutAction variant + table row; settings model list, apply string match, window category match; main.rs dispatch arm. Receipt: 058f1cfc ('make equalize a bindable keyboard action again') touched exactly those six source files for one action; 30e0c834 (Pi tab) did the same. Only the main.rs dispatch is compiler-checked (exhaustive match, also ratcheted by tools/check-reachability.sh:263-284). A missing BindingAction row leaves a parsed, configurable shortcut that never fires; a missing apply.rs string arm makes the settings row silently not save.

**Why it matters**

Adding or renaming an action requires knowing all eleven sites; the failure modes for the table row and the three string tables are silent. Exposure is modest: three action additions since July, keybindings.rs 7 commits.

**What the auditor ruled out**

Bindings::parse's doc names KeybindingsConfig::default() as 'the single source of truth' for defaults, which holds; the duplication is of the action set, not the defaults. The reachability ratchet parses `enum LayoutAction` text in keybindings.rs and LayoutAction:: names in main.rs, so the enum must stay a literal enum. bindings.copy/paste are read by field in main.rs:12749-12750 and search.rs:410-419, so some named access must remain. The settings files are another auditor's scope; I read only the cited ranges.

**Proposed change**

In keybindings.rs add one table `BINDABLE: &[Bindable]` with `struct Bindable { name: &'static str, group: BindingGroup, get: fn(&KeybindingsConfig) -> &KeyComboList, set: fn(&mut KeybindingsConfig, KeyComboList), fires: Fires }` where `enum Fires { Layout(LayoutAction), Terminal(&'static [u8]), Settings, Palette, Find, None }`. Bindings stores `Vec<BindingSet>` indexed by table position plus a `by_name` lookup (keeping `copy()`/`paste()` accessors); translate_layout_shortcut and translate_terminal_shortcut iterate the table in its order (preserving today's precedence: pane, workspace, tab, view). Then settings::model::keybinding_actions, apply_keybinding_*_actions and the window.rs group predicates derive from BINDABLE. Keep the LayoutAction enum and KeybindingsConfig struct untouched so the ratchet and the TOML format are unaffected. Add a test asserting every KeybindingsConfig field name appears in BINDABLE (serialize the default config to a map and compare key sets).

**Pinned by**

crates/scribe-client/src/keybindings/tests.rs (existing translation tests), settings/mod.rs keybinding_labels_are_sentence_case_product_language, tests/e2e/visual/settings-keybindings.sh and tab-window-chords.sh. New: table_covers_every_config_key and a precedence test fixing the current match order.

**Enables / depends on**

Command-palette rows could read the same table.

**Reviewer: what was re-checked**

Traced new_pi_tab and equalize through keybindings.rs:53-128 (Bindings field), 314-392 (parse line), 411-470 (LayoutAction variant), 667-761 (four BindingAction tables) and 635-660 (terminal shortcuts); settings/model.rs:163-215 (string list), settings/apply.rs:787-900 (four string-match setters ending in a tracing::warn for an unknown action, no error), settings/window.rs:8672-8730 (string category predicates); plus config field, Default entry and default fn in scribe-common. `git show --stat 058f1cfc` touches exactly keybindings.rs, keybindings/tests.rs, main.rs, settings/apply.rs, model.rs, window.rs and config.rs, as claimed. The silent-failure claims hold: settings/mod.rs:46-54 every_page_control_routes_through_apply cannot catch a missing apply arm because apply_keybinding_field only warns, and keybindings/tests.rs:133-190 all_layout_actions_resolve_from_defaults is itself a hand-written table, so it does not prove completeness. tools/check-reachability.sh:263-284 parses `enum LayoutAction` text and handle_layout_action in main.rs, as stated. Exposure is modest (keybindings.rs 7 commits; three action additions).

**Reviewer: corrections**

The finding misses a second ratchet coupling: tools/check-parity-inventory.sh:510-518 extracts `pub struct Bindings { ... }` from keybindings.rs and regex-matches `^    pub (\w+): BindingSet,` to compare against the parity inventory. The proposed `Bindings { Vec<BindingSet> indexed by table position }` would make that script die with 'no actions parsed from Bindings'. The real place count is higher than eleven: all_layout_actions_resolve_from_defaults (keybindings/tests.rs:133-180), specs/016-gpui-client-rebuild/parity-inventory.md and lat.md rows were also edited in 058f1cfc. The read side is already table-free: settings/values.rs:234-250 keybinding_combos reads by serializing KeybindingsConfig and indexing the map, with a comment that this avoids a getter that would drift from the setter. Precedence is not simply pane, workspace, tab, view: within the tab table NewWindow comes first and the AI-tab actions precede new_tab (keybindings.rs:717-744), and palette/settings/find are tested after all layout tables.

**Reviewer: assessment of the proposal**

Workable only if the Bindings struct keeps its named `pub x: BindingSet` fields (or the parity script is changed in the same commit); give the table `get: fn(&Bindings) -> &BindingSet` rather than replacing the struct. A cheaper cut gets most of the value: (1) write the settings setter the way the getter already works, by round-tripping KeybindingsConfig through a serde_json map, deleting the 55 string arms in apply.rs 809-900 and turning an unknown name into an Err; (2) add a test that keybinding_actions() equals the key set of the serialized default config; (3) add a test that every Bindings field is claimed by exactly one dispatch table. That leaves the dispatch tables and the window.rs section predicates, which change rarely. The full BINDABLE table is a 55-row, 4-fn-pointer structure and crosses into settings/ (another audit scope) and scribe-common; it must preserve the exact find_map order above, which no current test pins, so add the precedence test first. KeybindingsConfig serde shape must stay unchanged for existing config.toml files.

## grid-access-dup-1: Unchecked grid cell readers and the WRAPLINE logical-line walk exist in 3-4 private copies, with a 6-way test fixture and test-only ports beside them

- **Lane:** maintainability (1 duplication that must change together / 8 copy-pasted fixtures / 9 dead weight)
- **Reviewer verdict:** Partially confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/selection.rs:282-294 (read_cell / read_cell_char / read_cell_flags, pub)`
- `crates/scribe-client/src/url_detect.rs:34-51 (private copy of all three)`
- `crates/scribe-client/src/split_scroll.rs:240-247 (private copy of read_cell_flags)`
- `crates/scribe-client/src/terminal.rs:1222-1226 (read_row: the one clamped reader)`
- `crates/scribe-client/src/selection.rs:402-429 (logical_line_at)`
- `crates/scribe-client/src/smart_selection.rs:380-411 (LogicalLine::collect: the same two loops)`
- `crates/scribe-client/src/url_detect.rs:500-534 (collect_wrapped_logical_line)`
- `crates/scribe-client/src/split_scroll.rs:147-176 (align_pin_rows_to_logical_lines: upward half)`
- `crates/scribe-client/src/url_detect.rs:1506-1531, vi_mode.rs:50-75, split_scroll.rs:256-278, search.rs:1361-1385 (TestDims + term_with_output; also selection.rs and smart_selection.rs per dups.txt)`
- `crates/scribe-client/src/search.rs:35-158 (TerminalSearch + collect_matches: referenced only by its own tests)`
- `crates/scribe-client/src/mouse_state.rs:22-31 and 103-119 (second SelectionMode enum and edge_scroll_delta: no users)`
- `crates/scribe-client/src/split_scroll.rs:132-137 and 236 (live_cell_y_translation, hit_test_jump_btn: test-only)`

**Evidence**

Three modules index `term.grid()[line][col]` through their own copy of the same helper; only terminal.rs::read_row clamps the line first, with a comment that the clamp 'is what keeps a legal snapshot request from being a panic'. The copies do have to change together: making selection text extraction safe (term-grid-change-chokepoint-1) means touching each reader. The upward/downward WRAPLINE scan that defines a logical line is written out in selection.rs and smart_selection.rs identically and in two further variants. lat.md/client.md:794 explains the url_detect copy as a bead-ordering leftover ('Because the selection port lands in a separate bead, the two grid cell readers are defined locally'); that port has since landed. The clone report shows the 14-line TestDims/term_with_output block in six lib modules. Usage search over the crate: TerminalSearch (about 125 production lines plus a test module), mouse_state::SelectionMode, edge_scroll_delta, live_cell_y_translation and hit_test_jump_btn have no caller outside their own file's tests; being pub in the lib they never trip dead_code, and the reachability ratchet works per module, not per symbol.

**Why it matters**

A change to how cells are read safely or how a wrapped line is delimited (wide-char spacers at the wrap column, for example) must be made 3-4 times; the unused ports keep a second SelectionMode and a second search matcher alive for readers to trip over. Churn here is low (selection.rs 4 commits, smart_selection.rs 1, split_scroll.rs 3), so the value is mainly as the landing place for the panic fix.

**What the auditor ruled out**

lat.md/client.md:861 documents TerminalSearch as deliberately kept ('the matcher for a locally-owned Term, which the live find surface does not use'), so its removal is a judgement call for the owner; I list it rather than insist. selection.rs:20-21 documents the SelectionMode copy as temporary pending the mouse_state port, which has landed (main.rs imports ClickKind/MouseClickState from it). The url_detect variant of the walk is viewport-bounded on purpose, so it should call a shared primitive with bounds rather than be merged blindly.

**Proposed change**

Add lib module crates/scribe-client/src/grid_access.rs: `cell(term, Line, Column) -> Option<&Cell>` (checked against topmost_line/bottommost_line/columns), `cell_char`, `cell_flags` with safe defaults, and `logical_line_bounds(term, row, within: RangeInclusive<i32>) -> (i32, i32)`. Point selection.rs, smart_selection.rs, url_detect.rs and split_scroll.rs at it and delete their copies. Add `#[cfg(test)] pub(crate) mod test_term { TestDims, term_with_output }` in the same module and delete the six fixture copies. Separately, with the owner's agreement: delete mouse_state::SelectionMode, edge_scroll_delta, live_cell_y_translation, hit_test_jump_btn, and either delete TerminalSearch or mark it in tools/reachability-baseline.txt terms as unreached, updating lat.md/client.md:861 and the @lat test links.

**Pinned by**

selection.rs tests (word_bounds_follow_wrapped_line, line_bounds_span_wrapped_logical_line, wrapline_joins_wrapped_row_without_newline), smart_selection.rs tests (highest_precision_rule_wins), url_detect.rs tests (joins_whitespace_indented_table_urls_across_hard_breaks, osc8_segments_keep_full_and_partial_middle_rows_exact), split_scroll.rs pin_alignment_absorbs_soft_wrapped_logical_lines. `lat check` for the removed test anchors.

**Enables / depends on**

Carries the clamp that term-grid-change-chokepoint-1 step 2 needs.

**Reviewer: what was re-checked**

Facts confirmed. Three private copies of the unchecked reader: selection.rs:282-294, url_detect.rs:34-51, split_scroll.rs:245-247; read_row (terminal.rs:1222-1226) is the only clamped one. The WRAPLINE walk is byte-for-byte the same two loops in selection.rs:402-429 and smart_selection.rs:392-411; url_detect.rs:500-534 (forward-only, viewport-bounded, collects cells) and split_scroll.rs:147-176 (upward-only, capped by max_pin_rows) are different algorithms that share only the flag test. TestDims/term_with_output exists in six test modules (search.rs:1361, selection.rs:531, smart_selection.rs:456, split_scroll.rs:256, url_detect.rs:1507, vi_mode.rs:51), matching dups.txt lines 37-51. Usage grep over crates/: TerminalSearch and collect_matches are referenced only inside search.rs and its tests; mouse_state::SelectionMode (22-31) and edge_scroll_delta (111-119) have no users (main.rs:95 imports only ClickKind, MouseClickState; main.rs:126 uses selection::SelectionMode); live_cell_y_translation and hit_test_jump_btn are used only by split_scroll's own tests. selection.rs:20-21 and lat.md/client.md:794 both describe the copies as bead-ordering leftovers. What is weak is the co-change argument: only selection.rs's reader receives stale coordinates (extract_text); url_detect indexes rows inside the current viewport and split_scroll indexes boundary_row-1 >= 0 on the live screen, and smart_selection already imports selection's readers (smart_selection.rs:20) and range-checks rows (382-384). The panic fix needs a clamp in one place, not three. Churn is low (6 commits across selection, smart_selection, split_scroll, vi_mode, mouse_state since July).

**Reviewer: corrections**

The readers do not have to change together for the panic fix; that fix lives in selection.rs alone. 'WRAPLINE walk in 3-4 copies' is two identical copies plus two unrelated loops. TerminalSearch is documented as deliberately kept (lat.md/client.md:861: the matcher for a locally-owned Term, unused by the live find surface because scrollback lives on the server), so its removal is an owner decision, not dead-weight by oversight. split_scroll.rs:16's module doc and lat.md/client.md:3646 and 4581 still describe hit_test_jump_btn, the edge-scroll helper and live_cell_y_translation as part of the design.

**Reviewer: assessment of the proposal**

Split it. Worth doing, small and safe: delete mouse_state::SelectionMode, edge_scroll_delta, live_cell_y_translation and hit_test_jump_btn with their tests; point url_detect.rs and split_scroll.rs at selection's existing pub readers (no new module needed); have smart_selection call selection's logical_line_at (make it pub(crate)) instead of repeating the loops. These are compiler-checked and behaviour-preserving, but lat.md links and @lat test anchors must be updated and `lat check` run, and the stale doc at selection.rs:20-21 corrected. Not worth doing now: a new grid_access module with Option-returning accessors and a bounds-parameterised logical_line_bounds for four callers of which two are different algorithms; that is abstraction over snippets that do not co-change, in code with near-zero churn. A shared #[cfg(test)] fixture is harmless but only pays off on a fork API bump. Making all readers return defaults instead of panicking would also hide coordinate bugs in url_detect that today fail loudly in tests. No ratchet impact: tools/reachability-baseline.txt has no entries for these modules and the reachability gate is per module.

## Examined and found sound

- PaneGrid two-lock protocol (terminal.rs:1448-1517): order is stream -> published everywhere; the only reverse acquisition is try_lock in edit_view, and publish releases the stream before the publication lock, so a contending edit either lands in pending or gets the idle stream. No deadlock or lost edit found.
- Poison handling in PaneGrid (with_stream/publish/try_read): degrades to a logged no-op and never holds a guard across the early return; consistent with the rest of the client.
- PaneContentView::sync cache key (terminal_element.rs:426-463): prepared rows are keyed by row Arc identity, and the prepared cache is reset whenever font, palette, opacity or find highlights differ, so highlight changes cannot reuse stale resolved cells.
- advance_output / publish_content split (terminal.rs:358-383): content_stale is set on every redraw-producing advance and every presentation publishes before returning; damage is reset only in make_content. Sound.
- input.rs vs scribe-remote-core/src/keyboard.rs: the 12-line clone is the KeyInput shape; input.rs is a 93-line adapter that only swaps gpui::Modifiers for the core bitset. The encoder has one home. Not worth abstracting.
- link_at returning None inside the split-scroll pin (terminal.rs:1011-1021): documented in the doc comment as a deliberate limitation, not a bug.
- url_detect.rs holding both grid scanning and OS-opener process handling: two topics in one file, but no evidence they co-change (opener commits 2dfb48ff/a26a5f73 vs detection fixes e09ab9d0/00438a72 are disjoint); splitting is cosmetic.
- scrollbar.rs, mouse_reporting.rs, paste.rs, clipboard.rs: pure functions over small value types with inline tests; near-zero churn; nothing found.
- Prompt-jump lock order (main.rs:4523-4531): pane stream then prompt_marks, same as the drain, and the comment says so. Consistent at both sites I read.
- terminal.rs keyboard_mode / mouse_modes projections: read off TermMode with the intersects-vs-contains distinction documented and tested (kitty_set_reset_push_and_pop_stay_live, dec_modes_survive_the_kitty_opt_out).

## Not covered

Nothing was compiled or run (rubric): the out-of-bounds panic, the pin highlight mismatch and the saturation drift are established by reading Scribe's code and the pinned alacritty fork source in ~/.cargo/git, not by execution. Read in full: terminal.rs production code (1-1695), selection.rs production code, search.rs 1-352 and 845-900, input.rs, keybindings.rs 40-130/300-420/560-771, pane_shell.rs 1-480/765-1244/1400-1680. Outline plus spot reads only: terminal_element.rs image/placeholder painting, annotation and cursor painters (roughly 1140-2360), url_detect.rs heuristics and opener half (600-1475), smart_selection.rs action expansion, scrollbar.rs fade/thumb logic, preedit.rs Ime entity, paste.rs, clipboard.rs, mouse_reporting.rs, pane_shell.rs geometry/wire helpers (480-765, 1244-1400, 1681-1945), and the inline test modules and input/tests.rs, keybindings/tests.rs. session_lifecycle.rs, tab_session.rs, sync_frames.rs and settings/* are outside this scope and were read only where a finding depends on them. The interaction between PaneShell.shown_tabs and TabSessions' own active-tab state was not audited.
