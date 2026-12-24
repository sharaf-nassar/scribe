# Audit findings: client-view-state

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

crates/scribe-client/src/main.rs 1-8600 (bin crate; `mod x;` children share privacy). Two threads per window: IPC reader (tokio) and GPUI view. `Shared` (839-1002) is 43 fields, 29 `Arc<Mutex<_>>` + 7 atomics: per-topic mailboxes the reader writes and the view polls (render, `reconcile_panes` each frame, `poll_window_lifecycle` 200ms tick). `ReaderCtx` (18648) re-declares 37 of them. `TerminalView` (2242-2572) has 117 fields touched by 420 non-test fns. Measured clusters (fields/fns/self-contained fns): beads focus caches 10/15/13; tab-drag 8/23/12; workspace-drag 9/21/10; modal correlation 7/21/9; overlays 7/27/10; theme palettes 7/32 + config cache 6/30 (ctor and reload both derive); pane sizing 6/25/12; frame snapshot 7/11; tab strip/projects 8/38; pointer 4/32/20; `restore: RestoreRuntime` 1 field but 27 inner fields poked from 34 view fns. Hubs: `shared` (164 fns), `shell: PaneShell` (81), `sink` (44), `config` (42). Already-good sub-states: PaneShell, ClipboardSurfaces, NotificationSurfaces, PointerState, CiWindow, CursorBlink. Topology truth is split: reader owns `shared.tabs`/`server_topology`/`workspaces`; view owns `shell` and `reported_trees`; `shared.active_session` and `shared.attached` are written by both. Pane-size truth is split: view `pane_sizes`/`focused_pane_size`/`published_grid_area`/`grid_area`, mirror `shared.focused_size`, invalidation mailbox `shared.deferred_grids`, gate `restore.size_restore_in_flight()`. Ratchets: check-reachability.sh:185-195 follows top-level `mod x;` in main.rs, so child modules stay covered; parity inventory needs only `dispatch_server_message` in main.rs.

## client-view-state-1: Pane-size announce protocol is decided in five places across two threads, with the 'last told the server' cache on one side only

- **Lane:** maintainability (duplicated source of truth / god-type sub-state (lens 1+2))
- **Reviewer verdict:** Confirmed; value 4/5; effort L; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 4/5, confidence 4/5; effort L; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/main.rs:7743 (TerminalView::stream_session)`
- `crates/scribe-client/src/main.rs:8347 (TerminalView::publish_pane_sizes)`
- `crates/scribe-client/src/main.rs:8450 (adopt_focused_pane_size, mirrors into Shared::focused_size)`
- `crates/scribe-client/src/main.rs:7972 (sync_grid_geometry, published_grid_area latch)`
- `crates/scribe-client/src/main.rs:3927 (apply_chrome_geometry_change, hand-clears 4 caches)`
- `crates/scribe-client/src/main.rs:21634 (reader attach_session)`
- `crates/scribe-client/src/main.rs:20496 (reader reattach_visible_sessions) and :20464 (reattach_panes)`
- `crates/scribe-client/src/main.rs:18745 (reader_attach_size)`
- `crates/scribe-client/src/main.rs:856-866 and :949-954 (Shared::focused_size, Shared::deferred_grids)`
- `crates/scribe-client/src/main.rs:2308, 2321, 2295, 2292, 2340 (pane_sizes, focused_pane_size, published_grid_area, grid_area, terminal_size)`

**Evidence**

'What grid does this session's AttachSessions/Resize carry, and is it followed by Resize and RequestSnapshot?' is answered independently by: view stream_session (restore-in-flight => zero size + push deferred; else placed size -> cached -> focused_pane_size; subscribe-only shortcut when retained+unchanged+remote+connected), view publish_pane_sizes (cache diff, needs_seed, shared_grid gate, drains deferred), reader attach_session (shared grid or no display grid => zero + deferred; else display grid + Resize), reader reattach_visible_sessions (Codex or shared => zero + deferred; else display grid or focused fallback + Resize), and reader request_initial_session (20409, reader_attach_size). The 'zero size + park in deferred_grids' rule is spelled out three times (7752-7763, 20551-20555, 21672-21676). The cache `pane_sizes` lives on the view, so the reader, which also sends Resize, cannot record what it sent; `Shared::deferred_grids` exists only to let the reader invalidate it, and `Shared::focused_size` exists only to mirror `focused_pane_size` back. Receipt: `git log -G'pane_sizes'` on main.rs = 19 commits, 11 of them fixes, including ed8881d1 (Codex 0x0 attach size lost on reconnect), 0aba01cf (published a grid the client did not paint), 5484dd64, 7e2335be, 48c56709, 37fb3af0, f58fe9b2, 27162b8c, 872925f5. Comments at 8353-8360 and 21640-21650 describe SIGWINCH/refresh storms caused by one decider using the wrong size source.

**Why it matters**

Any change to sizing policy (a new deferral reason such as the Codex or shared-grid cases, a new chrome band that shortens a pane, a new attach path) must be applied to up to five deciders on two threads that cannot share the cache. Missing one produces a shrink+regrow of the PTY (two SIGWINCH, doubled replay) or a pane permanently skipped by the cache; both have already happened (ed8881d1 comment at 20547-20550: 'publish_pane_sizes would skip it forever').

**What the auditor ruled out**

lat.md/client.md lines 457-459, 637, 3688-3706 document each rule and the reason the reader 'has no layout', so the split is known and deliberate per rule; nothing documents a reason the decision table itself must be duplicated. `attach_dimensions_for_session` (20481) is already a pure helper but covers only the reader's zero-vs-grid choice. rebuild_font (4582) relies on TerminalSize carrying pixel metrics, so font changes need no reset: that part is sound. Not found in specs/017 or .beads.

**Proposed change**

Step 1 (pure, no behaviour change): add `enum GridAnnounce { Deferred, Sized { size, resize: bool, snapshot: bool }, SubscribeOnly, Skip }` and one `fn decide_announce(inputs: AnnounceInputs) -> GridAnnounce` (inputs: placed/cached/display-grid/focused sizes, restore_in_flight, shared_grid, is_codex, retained, first_publish, deferred) in a child module `pane_geometry.rs`; table-test it with the cases the four comments describe. Step 2: make stream_session, publish_pane_sizes, attach_session and reattach_panes call it and only perform the returned effect. Step 3: move `pane_sizes`, `focused_pane_size`, `published_grid_area`, `grid_area` and the deferred drain into `struct PaneGeometry` with `invalidate_all()` (replacing the four hand-clears at 3941-3946), `forget(session)` and `set_focused(size)` as the only writer of `Shared::focused_size`.

**Pinned by**

Existing: a_reattaching_codex_pane_announces_no_grid_and_no_resize (main.rs:23895), restored_state_gate_release_notifies_deferred_sizes_without_a_clock, the publish_pane_sizes view tests around main.rs:24114-24200, visual E2E window-chrome-bands.sh. Needed: a table test of decide_announce written before step 2.

**Enables / depends on**

Shrinks Shared by two fields; makes a later 'reader owns no sizing' step possible.

**Reviewer: what was re-checked**

Re-read every cited site in crates/scribe-client/src/main.rs. View stream_session (7743-7797) has its own rule set: restore-in-flight => zero TerminalSize + push to deferred_grids (7752-7763); otherwise placed -> cached -> focused size (7769-7772), a local reshape skipped under shared grid (7774), and the subscribe-only shortcut (7782-7787). publish_pane_sizes (8347-8442) drains deferred_grids, diffs pane_sizes, and computes needs_seed/reshaped (8372-8413). Reader attach_session (21634-21680): shared grid or no display grid => zero + deferred (21651-21676). Reader reattach_panes/reattach_visible_sessions (20464-20557): Codex or shared => zero + deferred, with the 'publish_pane_sizes would skip it forever' comment at 20547-20550. reader_attach_size (18745) feeds request_initial_session (20409). Shared::focused_size (856-866) and Shared::deferred_grids (949-954) are documented as existing because the reader cannot measure or reach pane_sizes. apply_chrome_geometry_change hand-clears four caches (3941-3946). git log -G'pane_sizes' gives 19 commits, 12 with a fix: subject, including HEAD 872925f5. lat.md/client.md:457, 637, 3688-3706 document each rule individually; none says the decision must be spread out. The structural issue is not in specs/017, specs/022 or .beads; specs/017 items 22 and 23 (spec.md:116-117) are earlier defects of this same family (reader attach at the fixed startup grid, redundant re-attach), which strengthens the receipt.

**Reviewer: corrections**

(1) Fix-commit count is 12 of 19, not 11. (2) There are more deciders than listed: dispatch_share_message parks every attached session in deferred_grids on a share-mode switch (21495-21500), a fourth writer of that queue; and two view CreateSession paths size from focused_pane_size (7550, 8180). (3) The four hand-clears at 3941-3946 include pane_bounds, which the proposed PaneGeometry field list omits. (4) The deciders do not implement one duplicated table: under a shared grid the view's stream_session still announces the placed size and sends Resize (7774-7792) while the reader's attach_session announces zero and defers (21651-21676). Codex deferral exists only on the reconnect path.

**Reviewer: assessment of the proposal**

Step 3 (a view-owned PaneGeometry holding pane_sizes, focused_pane_size, published_grid_area, grid_area and pane_bounds, with invalidate_all/forget/set_focused) is sound and is the low-risk slice. Steps 1-2 are weaker than claimed. A single decide_announce needs about ten inputs, half of them meaningless per caller, and it must either encode 'who is calling' or change behaviour to reconcile the shared-grid asymmetry above, so 'pure, no behaviour change' does not hold for step 2 as written. SIGWINCH and refresh-storm regressions are only observable in the Docker visual suites. Smaller alternative with most of the payoff: do step 3, and on the reader side give attach_session and reattach_panes one shared 'announce or defer' helper (attach_dimensions_for_session at 20481 is already half of it) that also performs the deferred_grids push, so the three hand-written 'zero + park' sites become one per thread. Table-test each thread's rule separately instead of forcing one cross-thread function. No ratchet impact: check-reachability.sh:186-195 picks up any top-level `mod x;` child of main.rs, and check-parity-inventory.sh only reads the dispatch_server_message body.

## client-view-state-2: `Shared::active_session` has four writers on two threads and two meanings; the focused-session invariant is held by convention and repaired every frame

- **Lane:** maintainability (invariant in convention, not type (lens 3) / duplicated truth)
- **Reviewer verdict:** Confirmed; value 4/5; effort L; regression risk high
- **Auditor scores:** Interest 4/5, Exposure 4/5, confidence 3/5; effort L; risk high; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/main.rs:853-855 (Shared::active_session)`
- `crates/scribe-client/src/main.rs:7733-7738 (TerminalView::attach, view writer)`
- `crates/scribe-client/src/main.rs:8656-8666 (reconcile_panes repair write) and :19719 (active_session_after_pane_reconcile)`
- `crates/scribe-client/src/main.rs:19766-19773 (reader on_session_exited Clear) and :21705-21712 (reader adopt_attached_session)`
- `crates/scribe-client/src/main.rs:4388-4393 (focused_session: two different answers depending on render_frames)`
- `crates/scribe-client/src/main.rs:4410 (render_focused_session = shell.focused_session)`
- `crates/scribe-client/src/main.rs:8669-8684 (tab_adoption_candidate consumes active_session as an adoption inbox)`
- `crates/scribe-client/src/main.rs:8480-8578 (adopt_server_topology) and :8638-8643 (retain pass skipped on adoption frame)`
- `docs/solutions/runtime-errors/active-session-diverges-on-background-tab-exit.md`
- `lat.md/client.md:788`

**Evidence**

The focused session is known in three places: `shell.focused_session(cx)` (layout, 8 call sites), `shared.active_session` (18 direct view reads plus 18 calls of `self.focused_session()`, 4 reader accesses), and `render_focused_session` (a per-frame copy of the first). `focused_session()` returns the layout's answer during render and the shared pointer outside it. The pointer is also the reader's way to say 'this new session wants a pane': adopt_attached_session sets it, and reconcile_panes feeds it to tab_adoption_candidate. lat.md:788 states the invariant as three separate writer rules. Receipt: docs/solutions entry records the chimera-pane bug (scribe-txyk) and says the earlier fix scribe-xpn 'fixed the same family' but 'three couplings survived'; later fix commits in the same family: f761328d (pane focus across session exits), 11458e9a (focus on visible split sibling), ee9d7279 (guard session adoption), f5ca195d (replay pairing). reconcile_panes has 15 commits. Related torn read: the reader publishes one SessionList as about ten separately locked writes (park_server_topology 20264, then 20285-20335), and reconcile_panes takes `shared.tabs` up to eight times per pass (8605, 8622, 8626, 8685, 8710, 8781, 8391, 8253); the comment at 8638-8642 says judging adopted regions against a stale strip 'is how workspaces get closed on the server', patched by skipping the retain pass for exactly one frame (guard introduced in e2a9b746 'workspace-loss fixes').

**Why it matters**

Every new path that moves focus or introduces a session (cross-window tab move, mirror, replay, project tabs) must know which of the three truths to read and which writer rule applies; a reader-side write made without knowing which region holds window focus retargets keystrokes and paint. The per-frame repair hides divergence instead of preventing it, so each new feature in this area has needed a follow-up fix.

**What the auditor ruled out**

lat.md:788 and :209 document the writer rules and the 'park tree before strip' ordering as intended design, so this is not an oversight; the finding is that the design needs three cooperating rules on two threads and has been broken repeatedly. Checked the reader needs to read the pointer for output gating (19929-19932), so a mirror in Shared must remain. Checked on_session_list is synchronous and OutboundSender::send (ipc_bridge.rs:1006) does not block, so the one-frame guard is very unlikely to be outrun today; I rate that as a latent risk only.

**Proposed change**

Make the view the only writer. (1) Add `adoption_inbox: Arc<Mutex<VecDeque<AdoptionRequest>>>` with `enum AdoptionRequest { Show(SessionId), Exited { session: SessionId, refocus: Option<SessionId> } }`; reader's adopt_attached_session and on_session_exited push instead of writing the pointer. (2) reconcile_panes drains the inbox in place of `tab_adoption_candidate(active, ..)` and applies the existing session_exit_focus rule on the view thread, where `shell` knows which region is focused. (3) Add `TerminalView::set_focused_session` as the single writer of a view field plus the Shared mirror (reader read-only); route the 18 direct `self.shared.active_session.lock()` reads through `focused_session()` and delete the render_frames branch at 4389-4391. (4) Separately and smaller: in reconcile_panes take one `TabSessions` clone at the top (report_workspace_tree already clones it at 8253) and store `server_topology` under the tabs mutex so tree and strip are published together, removing the `adopted` skip.

**Pinned by**

Existing unit tests: tabless_sessions_have_no_adoption_target (22882), adoption_skips_sessions_already_assigned_to_a_tab_tree (22929), server_topology_distinguishes_reconnect_echoes_from_ownership_changes (22606), session_exit_focus tests; visual E2E pane-workspace-layout.sh and workspace-cross-window.sh. Needed: a view-level test replaying the scribe-txyk sequence (background-region exit while another region is focused) through the inbox.

**Enables / depends on**

Prerequisite for moving topology adoption (adopt_server_topology, reconcile_panes, fill_* at 8480-8795) into a child module that owns `shell` + `reported_trees`.

**Reviewer: what was re-checked**

Writers of Shared::active_session (main.rs:855): view attach (7734-7736), view reconcile repair (8656-8666 via active_session_after_pane_reconcile at 19719), reader on_session_exited Clear (19769-19772), reader adopt_attached_session (21709-21711). That is four writers on two threads. focused_session() returns render_focused_session while render_frames is set and the shared pointer otherwise (4388-4393); render_focused_session is copied from shell.focused_session(cx) at 4410. Counts hold: 18 direct view-side `shared.active_session.lock()` sites (including the one inside focused_session), 18 `self.focused_session()` calls, 8 `shell.focused_session(cx)` calls, 4 reader accesses (19770, 19932, 20334, 21709). reconcile_panes feeds the pointer to tab_adoption_candidate (8669-8670), so it doubles as an adoption inbox. The retain pass is skipped on the adoption frame with the 'how workspaces get closed on the server' comment (8638-8643). docs/solutions/runtime-errors/active-session-diverges-on-background-tab-exit.md records the chimera-pane bug, says the earlier fix left 'three couplings', and its Prevention section states 'Anything on the IPC reader thread must not mutate focus-derived state (active_session)'. The reader still does so at 19770 and 21709, so the finding matches documented but unfinished guidance. lat.md/client.md:788 states the invariant as three writer rules. All cited fix commits exist. Not tracked in specs/017, specs/022 or .beads.

**Reviewer: corrections**

The two-thread, two-meaning diagnosis is accurate. Two claims about the proposal are imprecise. (a) The reader does not only gate output on the pointer (19929-19932): it reads its own earlier writes synchronously within a burst. sync_tab_strip passes `attached` into tabs.reconcile and decides whether to attach (21590-21604); session_exit_focus compares `attached` with the exited id (19627-19636); on_search_results gates on it (20146). (b) reconcile_panes cannot work from one TabSessions clone taken at the top: the strip is mutated mid-pass (order_by and show at 8526-8548, promote_pane_tabs at 8649 and 8752-8757) and the second shell.sync_tabs at 8685 must see those writes.

**Reviewer: assessment of the proposal**

Direction is right and agrees with the repo's own solutions doc, but the proposal as written would regress. If the reader only pushes AdoptionRequest and the view applies it a frame later, a SessionCreated followed by SessionList or SessionExited in the same reader burst sees a stale `attached`: sync_tab_strip re-attaches, or session_exit_focus returns Preserve instead of Refocus/Clear. The reader therefore needs its own reader-local 'last attached' value, separate from the view-owned focused session. That means the single pointer is split into two (reader attach intent and view focus), not replaced by an inbox plus a read-only mirror. Deleting the render_frames branch at 4389-4391 is not automatically behaviour-preserving either: that branch exists so one frame paints against one focus answer. Part (4) is not behaviour-preserving as stated, for reason (b) above; publishing tree and strip under one lock is feasible but touches every reader-side tabs writer (file_tree_pane_sessions, sync_tab_strip, open_created_tab). About 15 in-file tests write shared.active_session directly (21873-24846) and would need rewriting. Smaller first step: one reader-side setter and one view-side setter so each thread has a single write site, then route the event-handler reads through focused_session(). Needs a view-level test replaying the scribe-txyk sequence before anything moves.

## client-view-state-3: One modal slot with six side-channel reply Options: opening a second dialog silently drops a server-held prompt, and a confirmed risky paste can land in the wrong session

- **Lane:** stability (Option cluster encoding a state machine (lens 3))
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 2/5, confidence 4/5; effort M; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/main.rs:13359-13377 (open_dialog replaces self.dialog unconditionally)`
- `crates/scribe-client/src/main.rs:5388-5429 (route_dialog_outcome takes all four pending replies before matching)`
- `crates/scribe-client/src/main.rs:5619-5651 (request_paste_into sets paste_target; on_paste_gate_event opens the Paste dialog with no slot check)`
- `crates/scribe-client/src/mirror_window.rs:280-303 (mirror_key_down -> paste_clipboard_into, no dialog check)`
- `crates/scribe-client/src/paste.rs:196-219 (PasteGate::request / confirm)`
- `crates/scribe-client/src/main.rs:6175-6235 (poll_lan_approval, poll_agent_prompt: these do check self.dialog)`
- `crates/scribe-client/src/main.rs:15749-15763 (dismiss_retired_consent)`
- `crates/scribe-client/src/main.rs:2433-2455, 2515, 2025 (dialog, update_dialog_kind, pending_osc8_open, pending_lan_approval, pending_agent_prompt, paste_target, clipboard.pending_prompt)`

**Evidence**

What the open dialog is answering is not stored with the dialog: it sits in update_dialog_kind, pending_osc8_open, pending_lan_approval, pending_agent_prompt, clipboard.pending_prompt and paste_target, plus `Shared::agent_prompt.displayed`. open_dialog overwrites `self.dialog` without looking at any of them. Path A (verified by reading each hop): an agent-consent, LAN-approval or OSC 52 prompt is on screen; the user pastes multi-line text in a tab-mirror window (mirror_window.rs:295-296) -> request_paste_into -> PasteGate emits Confirm -> open_dialog(Paste) drops the consent DialogView without an outcome. When the paste dialog resolves, route_dialog_outcome `.take()`s pending_agent_prompt / pending_lan_approval / clipboard.pending_prompt at 5396-5399 and, because the outcome is Paste, discards them: no AgentPromptResponse, LanApprovalDecision or ClipboardAnswer is ever sent, although the comments at 6254-6259, 6287-6290 and 5790-5794 say each reply 'is not optional'. `slot.displayed` stays set. Path B: a risky paste is parked for mirror session A (paste_target = Some(A)); a second, non-risky paste from any mirror overwrites paste_target at 5633, is sent, and `take()`s it at 5644; confirming the dialog then calls deliver_paste(.., None), which falls back to the main window's active session (5696-5697), so the text the user confirmed for A is typed into a different shell. Receipt for the class: fixes 117b0716 (answered LAN prompt not cleared), 99affb79 (stale agent consent prompts), fe337c3f (modal keyboard routing); dismiss_retired_consent and the id guards at 6181 and 6243 exist to compensate for the same loose coupling.

**Why it matters**

Trigger A leaves a server-side call parked until its timeout (agent prompt: prompt_timeout_ms in agent_api/policy.rs:228 resolves it as a deny; LAN approval: peer held until the hold expires) and the user never sees the prompt again. Trigger B delivers confirmed multi-line or sudo text to the wrong PTY. Every new dialog kind adds another Option and another line in route_dialog_outcome that must be remembered.

**What the auditor ruled out**

Checked whether the main window can reach open_dialog while a dialog is up: handle_overlay_key (13681-13706) gives the dialog the keyboard and claim_shell_chord is gated on overlay_free, poll_* check `self.dialog.is_some()`, request_window_close checks is_none; so the main-window keyboard paths are guarded. The mirror path has no guard. Did not verify whether the dialog backdrop blocks the status-bar update CTA (13384) or a Ctrl+click OSC 8 open (5373), which also call open_dialog unguarded. disconnect_dialog is deliberately separate ('can cover a pending prompt without resolving it', 2434) and is fine. Whether the OSC 52 prompt has a server timeout was not established (clipboard_state.rs shows only a burst window). Not tracked in .beads or specs/017.

**Proposed change**

Store the reply with the dialog: `struct OpenModal { view: Entity<DialogView>, reply: ModalReply }` and `enum ModalReply { Plain, Update(UpdateDialogKind), Osc8(PendingOsc8Open), LanApproval(u64), Clipboard(ClipboardPrompt), AgentConsent(PromptId, AgentCapability), Paste }`; `dialog: Option<OpenModal>` replaces five fields. `open_dialog(dialog, reply)` first takes the existing OpenModal and, if its reply is server-held, either refuses to open (re-park the newcomer: the paste gate already keeps its ParkedPaste) or sends the safe decline. route_dialog_outcome matches on (outcome, reply) instead of four take()s. Move the paste destination into `ParkedPaste { target: Option<SessionId>, .. }` and delete `paste_target`.

**Pinned by**

Existing: a_withdrawn_agent_prompt_closes_its_dialog_without_a_decision (22976), remote_disconnect_can_cover_a_prompt_without_answering_it. Needed: (1) view test: raise AgentConsent, call request_paste_into with a risky text and Some(session), assert the consent prompt is still answerable or was declined on the wire; (2) gate test: park for target A, send a benign paste, confirm, assert delivery to A.

**Enables / depends on**

Removes 5 fields from TerminalView and makes dismiss_retired_consent a match on the reply instead of a probe of two Options.

**Reviewer: what was re-checked**

Traced both paths hop by hop. open_dialog (main.rs:13359-13377) clears palette, menu and probe, then assigns self.dialog with no check of the existing slot or of the reply Options. Path A: mirror_window.rs:830 -> mirror_key_down (280-303) -> paste_clipboard_into(Some(session)) (main.rs:5589-5593) -> request_paste_into (5619-5637) -> PasteGate::request emits Confirm for risky text (paste.rs:196-210) -> on_paste_gate_event -> open_dialog(Paste) (5647-5649). The consent, LAN or OSC 52 DialogView is dropped without an outcome. When the paste dialog resolves, route_dialog_outcome takes pending_osc8_open, pending_lan_approval, clipboard.pending_prompt and pending_agent_prompt up front (5396-5399) and, on a Paste outcome, discards them, so answer_agent_prompt, route_lan_approval_action and answer_clipboard_prompt never run, although their comments call the reply 'not optional' (6254-6259, 6287-6290, 5790-5794). Path B: request_paste_into overwrites paste_target (5633); a benign second paste takes it on Send (5644); confirming the parked paste then calls deliver_paste(.., None), which falls back to the main window's active session (5695-5697). PasteGate's Send event carries no target (paste.rs:215-219). Main-window keyboard paths are guarded as the auditor said (13681-13706; poll_* check self.dialog at 5727, 6188, 6219; request_window_close at 6312). The server-side agent prompt timeout exists (agent_api/policy.rs:228). Not tracked in specs/017, specs/022 or .beads; lat.md does not describe replacement as intended.

**Reviewer: corrections**

The exposure is wider than 'the mirror path only'. (1) poll_remote_actions (7404-7423) drains server-dispatched automation with no dialog check into execute_automation_action (5059-5130), which reaches open_update_dialog (5123) and dispatch_key_action (5112). A `scribe action` or an agent can therefore replace a consent modal without any mirror window (open_update_dialog still needs an update confirmation to be available, 13384-13388). (2) The id guards the auditor describes as compensation do not do what their comments say: close_withdrawn_agent_prompt (6242-6250) and poll_lan_approval (6179-6186) check only the pending id, which is still set after another modal replaced the consent one. A server withdrawal arriving while the paste dialog is up therefore sets self.dialog = None on the paste dialog and strands PasteGate.parked. (3) The 'six side-channel Options' count is right: update_dialog_kind, pending_osc8_open, pending_lan_approval, pending_agent_prompt, clipboard.pending_prompt, paste_target.

**Reviewer: assessment of the proposal**

OpenModal { view, reply: ModalReply } is the right shape and would work: the reply travels with the dialog, route_dialog_outcome matches on (outcome, reply), and dismiss_retired_consent, close_withdrawn_agent_prompt and poll_lan_approval become matches on the stored reply, which also fixes correction (2). Decide the policy explicitly when a newcomer meets a server-held reply. Refusing the newcomer is safest for paste, because the gate keeps its ParkedPaste, but then the gate must be cancelled or the paste re-raised later, otherwise is_parked stays true with no dialog. Moving the target into ParkedPaste and the Send event removes Path B on its own. A much smaller stability-only fix (S) gets most of the safety payoff: have open_dialog return early or send the safe decline when a server-held reply is pending, and carry the target on PasteGateEvent::Send. The enum refactor (M) is what removes the five fields. Both proposed pinning tests can be written as gpui::test cases like the existing ones at 22024 and 22976. Behaviour changes by design, so it cannot be validated by the compiler alone.

## client-view-state-4: `ReaderCtx` hand-mirrors 37 of `Shared`'s 43 fields; every new reader-to-view channel is four edits

- **Lane:** maintainability (change amplification / hand-mirrored type (lens 1))
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 4/5, confidence 5/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/main.rs:839-1002 (struct Shared, derive(Clone))`
- `crates/scribe-client/src/main.rs:16536-16585 (the one Shared literal, prepare_window_backend)`
- crates/scribe-client/src/main.rs:17668-17689 (IpcThread already holds `shared: Shared`)
- `crates/scribe-client/src/main.rs:18138-18183 (reader_ctx: 37 Arc::clone lines)`
- `crates/scribe-client/src/main.rs:18648-18737 (struct ReaderCtx)`

**Evidence**

Scripted comparison of the two field lists: ReaderCtx has 42 fields, 37 are name-for-name copies of Shared fields, 5 are its own (is_remote, fan_out_other_windows, out_tx, in_tx, sink). Only 6 Shared fields are withheld (remote_target, connected, reclaim, ci_owner_controls, process_shutdown, notification_focus). Shared is `#[derive(Clone)]` and every field is an Arc or Copy, so a clone is the same cost as reader_ctx. Adding one mailbox requires: Shared field, Shared literal, ReaderCtx field (with a 'see the X field of Shared' doc comment, e.g. 18660, 18683-18686, 18705-18707), reader_ctx line. Receipt: xray shows struct Shared 26 commits, struct ReaderCtx 19, fn reader_ctx 16; `git log -G` on the `Arc::clone(&ctx.shared.` lines = 18 commits.

**Why it matters**

Two of the four edits per new channel are pure transcription, performed about 18 times since July; the mirror also hides that reader and view share one object, which is why field docs are duplicated and cross-referenced by prose.

**What the auditor ruled out**

Looked for an intent to narrow the reader's access: the doc comment at 18134-18137 only explains why channels stay with the supervisor; with 37 of 43 exposed, the mirror is not an access boundary. `ReaderCtx {` is constructed in exactly one place (18139), so tests do not depend on its literal shape. check-parity-inventory.sh:524-526 parses only the body of dispatch_server_message, which this does not move.

**Proposed change**

`struct ReaderCtx { shared: Shared, is_remote: bool, fan_out_other_windows: bool, out_tx: OutboundSender, in_tx: InboundSender, sink: IpcSink }`; reader_ctx becomes `ReaderCtx { shared: ctx.shared.clone(), .. }`; mechanically rewrite the 152 `ctx.<field>` uses of mirrored fields to `ctx.shared.<field>` (or add `impl Deref<Target = Shared> for ReaderCtx` to make it a zero-diff change for the 54 functions taking `&ReaderCtx`). Delete the duplicated field docs.

**Pinned by**

Compiler only; the existing reader tests that build a context through reader_ctx cover it.

**Enables / depends on**

Makes later grouping of Shared (for example one `ReaderInbox` for the ten tick-drained queues: bells, ai_notices, notification_focus, deferred_grids, workspaces, server_topology, clipboard, agent_prompt, lan, remote) a one-struct change.

**Reviewer: what was re-checked**

Re-derived the field lists by script from main.rs:839-1002 and 18648-18737: Shared has 43 fields, ReaderCtx 42, 37 match by name, 5 are reader-only (is_remote, fan_out_other_windows, out_tx, in_tx, sink), and 6 Shared fields are withheld (remote_target, connected, reclaim, ci_owner_controls, process_shutdown, notification_focus). reader_ctx (18138-18183) is 37 Arc::clone lines plus is_remote derived from shared.remote_target. Shared is #[derive(Clone)] (838) and IpcThread already holds `shared: Shared` (17668-17670). `ReaderCtx {` is constructed only at 18139; tests build it through reader_ctx (22085, 22160, 22348). 54 functions take &ReaderCtx. Uses of mirrored fields through ctx: 140 in production code plus 12 in tests, 152 in total. The duplicated 'see the X field of Shared' doc comments are at 18660, 18683-18686, 18694, 18699-18707, 18716-18721. No Arc::strong_count, Weak or Drop impl on any Shared field (grep of main.rs), so an extra clone of the six withheld handles changes no behaviour. No comment, lat.md section or spec describes the mirror as an access boundary; the doc at 18134-18137 only explains why channels stay with the supervisor.

**Reviewer: corrections**

None of substance. The '152 uses' figure includes 12 in the test module. The reader gains type-level access to six handles it does not have today (connected, reclaim, process_shutdown and others); nothing relies on that narrowing, but it should be acknowledged.

**Reviewer: assessment of the proposal**

Works as described and is fully compiler-checked. Prefer the explicit `ctx.shared.<field>` rewrite over `impl Deref<Target = Shared>`: Deref on a non-pointer hides which struct owns a field, which is the confusion the finding complains about, and the rewrite is mechanical. `ctx` is also the conventional name for GPUI Context parameters in the same file, so a blind regex would over-match; let the compiler drive the rewrite. Ratchets are unaffected: check-parity-inventory.sh parses only the dispatch_server_message arms (line 524 onward) and check-reachability.sh does not look at field paths. Payoff is modest: two transcription edits saved per new channel and one doc location instead of two.

## client-view-state-5: Three cleanly separable sub-states hold 33 of TerminalView's 117 fields: board focus caches, config-derived style, toasts

- **Lane:** maintainability (god type decomposition by owned state (lens 2))
- **Reviewer verdict:** Partially confirmed; value 2/5; effort M; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/main.rs:2242-2572 (struct TerminalView)`
- `crates/scribe-client/src/main.rs:3339-3508 (new_with_runtime, 117-line literal)`
- `crates/scribe-client/src/main.rs:2463-2498 (visible_beads_boards, beads_strip_views, beads_panel_views, flow_node_controls, lane_tab_focus, flow_band_focus, flow_focused_node, row_focus)`
- `crates/scribe-client/src/main.rs:15032-15118 (sync_lane_tab_focus, sync_row_focus, sync_flow_focus)`
- `crates/scribe-client/src/main.rs:3360-3381, 3406, 3455 (ctor derivation of palettes and config cache)`
- `crates/scribe-client/src/main.rs:3841-3917 (apply_config_reload re-derives the same values), :3927, :3958, :3969, :3983`
- `crates/scribe-client/src/main.rs:5466-5488 (push_toast, render_toasts)`
- `tools/check-reachability.sh:185-195`

**Evidence**

Field-to-function map built by script over main.rs, project_tabs.rs and mirror_window.rs (420 non-test fns). Board focus cluster: 10 fields, 15 fns, 13 of which touch no other cluster; each map is a per-workspace cache of FocusHandles kept only because GPUI drops unmounted tab stops (2473-2498), and each sync_* repeats 'retain against visible boards, then or_insert handles'. Config-derived cluster: status_colors, beads_colors, prompt_colors, chrome, terminal_colors, opacity, highlight_colors, stats_config, context_thresholds, prompt_bar, smart_selection, tab_bar_height, status_bar_height = 13 fields that are pure functions of ConfigRuntime (+ remote flag), derived once in the constructor and again, with separate code, in apply_config_reload. Toasts: 2 fields, 2 fns. Receipt: `struct TerminalView` 52 commits and `fn new`/`new_with_runtime` 57+18 commits in the xray, i.e. nearly every feature adds a field and a constructor line; render_beads_boards 20 and sync_beads_board_strips 17 commits; e21749ba is a past case of a config-derived value (AI state colours, seeded at 16559) not being refreshed on reload; 5804da8d already merged one pair of duplicated reload paths.

**Why it matters**

A new board control needs a field, a constructor line, a sync fn and a prune rule spread over a 12.8k-line impl; a new config-derived value needs a field, a constructor derivation and a reload derivation, and omitting the reload half compiles and passes tests while the setting silently stops hot-reloading.

**What the auditor ruled out**

Checked the less clean clusters and deliberately excluded them: tab-drag (8 fields) and workspace-drag (9 fields) are separable but have only 4 commits each touching their fields, so extraction buys little; overlays/modal are entangled with each other (18 shared fns) and are covered by finding 3; sizing and restore are covered by findings 1 and 6. Checked precedent and privacy: project_tabs.rs and mirror_window.rs are bin child modules using `pub(super)`, and check-reachability.sh resolves every top-level `mod x;` in main.rs, so new child modules need no ratchet change. theme_palettes (3511) is already shared by ctor and reload; the proposal extends that pattern.

**Proposed change**

(1) `board_focus.rs`: `struct BoardFocus { visible: Vec<(WorkspaceId, bool)>, strips, panels, flow_nodes, lane_tabs, flow_bands, flow_focused, rows }` with `sync(&mut self, boards: &mut BeadsBoards, window, cx)` absorbing the three sync_* bodies and one `retain_visible()`; TerminalView keeps `boards: BoardFocus`. (2) `view_style.rs`: `struct ViewStyle { chrome, status, terminal, prompt, highlight, beads, opacity, tab_bar_height, status_bar_height, stats, context_thresholds, prompt_bar, smart_selection }` with `ViewStyle::from_config(&ConfigRuntime, remote: bool) -> Self`; the constructor calls it once and apply_config_reload replaces `self.style` wholesale, then runs the side effects (titlebar push, pane-geometry invalidation when heights differ, overlay teardown when theme changed) by comparing old and new. (3) `struct Toasts { items, seq }` with push/render. Do them in that order; each is independent.

**Pinned by**

Existing config/tests.rs reload-plan tests, visual E2E window-chrome-bands.sh and ai-indicator.sh for reload, beads board E2E and the in-file board view tests. Needed: one unit test that ViewStyle::from_config on two configs differs exactly in the fields the plan flags.

**Enables / depends on**

Cuts the constructor literal by about 30 lines and gives later extractions (drag states) a pattern to follow.

**Reviewer: what was re-checked**

Board-focus cluster holds. A field-to-function scan over main.rs, project_tabs.rs and mirror_window.rs finds visible_beads_boards, beads_strip_views, beads_panel_views, flow_node_controls, lane_tab_focus, flow_band_focus, flow_focused_node, row_focus (plus beads_editor and last_beads_poll) used by 15 functions. sync_lane_tab_focus, sync_row_focus, sync_flow_focus and sync_flow_node_controls (15032-15118, 15418-15454) each repeat 'retain against the visible set, then or_insert handles' and need only the shared beads Arcs, &Window and &App. Config-derived cluster: the 13 named fields are derived in new_with_runtime (3360-3381, 3406, 3455) and again by separate code in apply_config_reload (3849-3883) and its helpers (3927, 3958, 3969); theme_palettes (3511) is already shared. Toasts: 2 fields, 2 functions (5466-5488). check-reachability.sh:186-195 does resolve every top-level `mod x;`, so new child modules need no ratchet change. The weaker parts are the config-cluster receipt and the proposed ViewStyle mechanism; see corrections.

**Reviewer: corrections**

(1) TerminalView has 117 fields by count (2242-2572); the rubric's 111 is stale. But '33 of 117' does not add up: the three clusters as enumerated are 8 named board fields (10 with beads_editor and last_beads_poll), 13 and 2, so 23-25. (2) e21749ba is not a receipt for ViewStyle: that fix added `ai.tracker.reconfigure(...)` on Shared.ai (now 3884-3886), a value pushed into another owner, not a TerminalView field, so ViewStyle::from_config would not have prevented it. The paste gate, notification center, titlebar palette and scrollbar style (3850, 3888, 3893, 3983-3985) are the same kind and stay outside ViewStyle. 48c56709 and 37fb3af0 were config keys with no runtime consumer at all, a different class. (3) The config cluster is not a disjoint method set: its fields are read from 54 functions (chrome 27 sites, tab_bar_height 26, opacity 15). It is a widely read data clump, and wrapping it is roughly 110 mechanical renames. (4) ci_action_focus and jump_button_focus (2502-2504) are the same FocusHandle-cache pattern and were not mentioned.

**Reviewer: assessment of the proposal**

(1) BoardFocus as a child module is a clean extraction by owned state and can be a pure move; note that sync_strip_view and sync_panel_view create entities, so those methods need &mut App. (2) ViewStyle with wholesale replacement and old-versus-new diffing for side effects would duplicate the job of ConfigReloadPlan, whose flags (config.rs:140-165) are computed from the config diff and pinned by config/tests.rs. It also needs PartialEq on every palette, and it changes when overlays are torn down if a derived value differs without the plan flag set. That part is not behaviour-preserving by construction. Smaller alternative: one `fn unflagged_terminal_settings(&ConfigRuntime)` used by both the constructor and the unflagged tail of the reload (3879-3883), keeping the plan flags. (3) Toasts is two fields and two functions with negligible churn; extracting it is an anti-finding (stable code, no stability risk). Net: do (1), skip or shrink (2), drop (3). Parts (1) and (3) alone would be compiler-validated; the finding as proposed is not, because of (2).

## client-view-state-6: `RestoreRuntime` is a 27-field bag driven from 34 view methods; the window-placement machine is two Option pairs plus an enum whose 'pending' predicate is recomputed at call sites

- **Lane:** maintainability (extracted in name only / Option cluster as state machine (lens 2+3))
- **Reviewer verdict:** Partially confirmed; value 3/5; effort M; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 4/5; effort M; risk medium; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/main.rs:1682-1768 (struct RestoreRuntime)`
- `crates/scribe-client/src/main.rs:1838-1871 (RestorePlacement::settled takes a caller-computed bool)`
- `crates/scribe-client/src/main.rs:1997-1999 (size_restore_in_flight: 2 of the 4 Options)`
- `crates/scribe-client/src/main.rs:2931-3072 (apply_saved_position, apply_saved_window_state, verify_restored_state, complete_restored_state, apply_saved_desktop, apply_pending_minimize)`
- `crates/scribe-client/src/main.rs:3126-3172 (verify_restored_position)`
- `crates/scribe-client/src/main.rs:3185-3281 (capture_geometry; 4-Option predicate at 3186-3191)`
- `crates/scribe-client/src/main.rs:4569-4571 (apply_zoom writes restore.geometry_dirty_since directly)`
- `crates/scribe-client/src/main.rs:8483, 8670, 8775-8792 (topology code reads and clears restore.replaying)`

**Evidence**

RestoreRuntime has 5 methods of its own but `self.restore.` appears 99 times in 34 TerminalView functions. Twelve of its fields form one X11 placement machine (pending_position -> position_target -> done; pending_state -> state_target{attempts} -> done; pending_minimize; pending_desktop; monitor; placement; assigned_geometry; geometry; saved_geometry; geometry_dirty_since) whose transitions are written inline in view methods at 2932-2934, 2953-2957, 3002-3003, 3023, 3131, 3269-3279. 'Is a restore still pending' is evaluated twice with different subsets: all four Options at 3186-3190 and two at 1998. The other fifteen fields are an unrelated concern (launch bindings, snapshot debounce, replay flag) that the topology code reads directly. Receipt: `git log -G` over the placement field names = 15 commits, 7 fixes (791f59b0 assert maximize, 4a6e2033, 3185ddab, 33121320, 15456696, 46c6c959, 0b172e70); capture_geometry alone has 17 commits; further restore fixes fc4d729e, 58720df3, 35ac89cf, 2e0d9a5d.

**Why it matters**

Adding a restored property (the history shows desktop, minimized, fullscreen, zoom, board pins each arriving as its own commit) means adding a pending/target Option pair, remembering to add it to one or both hand-written predicates, and adding an apply and a verify method to TerminalView. Forgetting the predicate persists a pre-restore reading over the saved record, which is the bug 15456696 and the comment at 1832-1836 describe ('turned a single misplaced restore into a permanent one').

**What the auditor ruled out**

The doc comment at 1679-1681 argues the two halves belong together because both are cleared by the same close/quit; that justifies one owner for clearing, not shared field access. size_restore_in_flight's doc (1987-1996) explains why position/desktop/minimize are excluded there, so the two predicates differing is intended; the issue is that both are open-coded over raw Options. The placement methods use only `monitor::*` free functions and `&Window`, plus resolve_root_origin's small cache (x11_origin), so they do not need the rest of TerminalView.

**Proposed change**

Child module `window_placement.rs`: `struct WindowPlacement { position: Step<((i32,i32), WindowState), ((i32,i32), Instant)>, state: Step<WindowState, StateAssert>, minimize: Option<WindowState>, desktop: Option<u32>, monitor, phase: RestorePlacement, assigned: AssignedGeometry, live: Option<WindowGeometry>, saved: Option<WindowGeometry>, dirty_since: Option<Instant>, root_origin_cache }` with `enum Step<P, T> { Pending(P), Asserted(T), Done }`. Move the seven apply/verify methods onto it as `apply_first_paint(&mut self, window)`, `verify(&mut self, window) -> PlacementChange` (view calls cx.notify() on Released), `in_flight()`, `size_in_flight()`, `record(&mut self, geometry) -> bool` (the tail of capture_geometry) and `mark_dirty()` (for apply_zoom). RestoreRuntime keeps `placement: WindowPlacement` plus the snapshot/bindings half; give `replaying` accessor methods (`is_replaying`, `finish_replay`).

**Pinned by**

Existing: restore_placement_suppresses_capture_until_the_landing_settles (24613), a_state_only_record_keeps_the_placement_open_until_the_assert_clears (24045), restored_state_gate_release_notifies_deferred_sizes_without_a_clock, refused_restore_claim_is_dropped_before_session_list (24664), matching_restore_claim_waits_for_cold_or_warm_decision (24695). X11 behaviour itself is only covered by the Docker visual restore scripts.

**Enables / depends on**

Removes about 350 lines (2931-3281) and 3 fields (last_window_bounds stays; x11_origin moves) from the TerminalView impl; finding 1's `restore_in_flight` input becomes one method call.

**Reviewer: what was re-checked**

Read RestoreRuntime (main.rs:1682-1768), RestorePlacement::settled (1862-1870), size_restore_in_flight (1997-1999), the apply/verify methods (2931-3072, 3126-3172) and capture_geometry (3185-3281). The placement machine is driven inline from TerminalView: pending_position -> position_target (2932-2934, 3127-3131), pending_state -> state_target with attempts (2953-2957, 2980-3003, 3008-3023), pending_desktop (3046), pending_minimize (3069). 'Restore still pending' is open-coded twice over raw Options: four at 3186-3190 and two at 1998. The doc at 1987-1996 explains why the subsets differ, so the difference is intended. RestoreRuntime has five methods of its own (from_seed, adopt_assigned_window, adopt_geometry_record, size_restore_in_flight, mark_layout_dirty). Topology code reads and clears restore.replaying directly (8483, 8670, 8775, 8792) and apply_zoom writes geometry_dirty_since (4569-4571). Two stronger receipts than the auditor gave: pickaxe shows the state half of the four-Option predicate (`self.restore.state_target.is_some()`) was added later, in 0b172e70, so the predicate has already lagged a new restored property once; and the test a_state_only_record_keeps_the_placement_open_until_the_assert_clears re-derives its own two-Option predicate at 24069 instead of exercising the production one, so nothing pins 3186-3190. Not tracked in specs/017, specs/022 or .beads.

**Reviewer: corrections**

RestoreRuntime has 24 fields, not 27: 12 in the placement machine and 12 others (not 15). `self.restore.` appears 95 times in 34 functions in production code (auditor: 99). The doc at 1679-1681 does state a deliberate reason for keeping both halves in one struct (both cleared by the same close or quit), so 'extracted in name only' is harsh; the real issue is the open-coded transitions and predicate.

**Reviewer: assessment of the proposal**

Workable, with couplings the proposal glosses over. (a) x11_origin is not placement-private: resolve_root_origin (3083-3096) also serves root_window_bounds (3104-3108) for tear-out drags, so the cache should stay on the view and be passed in. (b) geometry_dirty_since is overloaded: for remote windows it is the 'persist remote zoom' flag (4569-4571, 7283-7295), so mark_dirty() must keep that meaning or the remote-zoom path needs its own flag. (c) flush_geometry_now (7279-7305) straddles both halves: registry and window_id on the snapshot side, geometry and saved_geometry on the placement side. (d) The in-file tests read and write pending_state, state_target, pending_position and placement directly (24059-24084, and the gpui test near 24130); a child module forces pub(super) fields or moving those tests. (e) The generic Step<P, T> is speculative: the position and state machines differ (state re-asserts with an attempt bound, position never re-asserts), so two plain enums or the existing Options behind methods are enough. Smaller change with most of the invariant payoff (S, compiler-checked): add RestoreRuntime::placement_pending() and placement_settled() next to size_restore_in_flight, call them from capture_geometry and from the test at 24069, and add is_replaying()/finish_replay(). After that, move the apply/verify methods onto RestoreRuntime taking &Window. X11 behaviour is only covered by the Docker visual restore scripts, so the full move is not verifiable by cargo test alone.

## Examined and found sound

- `project_selections` (main.rs:2347) has zero uses in main.rs but is live in project_tabs.rs:323 and :350; not a dead field.
- ProcessShutdown view counting (721-756) with `process_shutdown_finished` in finish_exit (6742-6770) and Drop (14098-14107): the flag makes the decrement idempotent on every exit path.
- Overlay keyboard precedence chain in handle_overlay_key (13624-13706): hand-ordered, but docs/solutions/conventions/keyboard-owner-by-router-precedence-not-gpui-focus.md documents router precedence as the intended ownership model.
- pane_viewport fallback vs measured_pane_viewport (7933-7960): every publishing path I read (sync_grid_geometry, publish_pane_sizes, placed_pane_size) uses the measured one, as lat.md:637 requires.
- `reported_trees` history (2330, 8247-8275, ServerTopology::should_adopt 697-713): small, two owners, exact-equality throttle is sound and unit-tested (22606).
- ClipboardSurfaces, NotificationSurfaces, PointerState, TerminalFocus/CursorBlink, CiWindow (2013-2223): already cohesive sub-states with their own invariants; good models for further extraction.
- Tab-drag (8 fields, 23 fns) and workspace-drag (9 fields, 21 fns) clusters: separable, but only 4 commits each have touched their fields, so extraction has low payoff now.
- theme_palettes (3511-3529) is already the single derivation for chrome/status/terminal/scrollbar palettes in both constructor and reload (refactor 5804da8d).
- ReaderCtx as an access boundary: it withholds only 6 of 43 Shared fields, so it is not functioning as one (see finding 4).
- Ratchets: check-reachability.sh:185-195 resolves each top-level `mod x;` of main.rs to x.rs or x/mod.rs, so the child modules proposed here stay inside the live set; check-parity-inventory.sh:524-526 needs only dispatch_server_message's body in main.rs, which no proposal moves.
- rebuild_font (4578-4585) not clearing pane_sizes: correct, because TerminalSize carries cell pixel metrics so the cache diff sees a font change.
- One-frame `adopted` guard in reconcile_panes (8638-8643): on_session_list is synchronous and OutboundSender::send (ipc_bridge.rs:1006) does not block, so the reader finishes the strip rebuild long before a second frame; latent, not a live defect.

## Not covered

Read in full: 630-1090, 1676-2600, 2849-3540, 3636-4015, 4371-4440, 4563-4595, 5384-5440, 5580-5820, 5968-5996, 6170-6365, 6664-6785, 7526-7830, 7925-8860, plus out-of-range supporting code (13353-13500, 13560-13706, 14960-15124, 15749-15763, 16455-16610, 18130-18183, 18648-18760, 19707-19780, 20244-20337, 20395-20557, 21625-21712, mirror_window.rs 160-318, paste.rs 196-226). Outline and grep only: 1-630 (ClientAction, AiChrome), 1090-1676 (link/OSC 8 types, ColdStart, WindowSeed), 4017-4370 (tab strip partition, sync_tabs, handle_layout_action), 4600-5380 (settings anchor, palette/automation actions, remote connect), 6400-6660 and 6780-7525 (notifications, transfers, restore polling and cold-restart replay, snapshot flush). The drag code (9500-11400) and Beads/CI rendering were assessed through field-usage statistics and git history, not read. Mutex-poison policy was not audited: 167 `self.shared.*.lock()` sites degrade silently in at least three styles (skip, warn+skip, into_inner at 1071) under panic=unwind with no panic hook; that belongs to a concurrency pass. For finding 3 I did not establish whether the dialog backdrop blocks the two other unguarded open_dialog callers (5373, 13393) or whether the server times out an unanswered OSC 52 prompt. Nothing was compiled or run (read-only rule), so all behaviour claims come from reading code.
