# Audit findings: client-settings

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

crates/scribe-client/src/settings (15,014 lines). model.rs: SettingsPage (11) + Control{key:String,label,kind:ControlKind} lists per page; 72 static dotted keys + generated ai_states/ANSI/badge keys + 56 keybinding actions; gate() dependency table. values.rs: current_value(config,key)->serde_json::Value by string match (read side). apply.rs: apply_settings_change(json &str) = load_config -> apply_config_key (two-level string router, 81 keys, 137 literals) -> save_config (whole-file TOML, atomic+fsync). window.rs (9,782; ~740 tests): SettingsWindow GPUI view, 52 fields; owns a ScribeConfig copy reloaded from disk after every commit; rendering is data-driven by ControlKind (render_value_widget), but sections (control_section), special rows and action dispatch are per-key string matches. Runtime panels drawn directly by the window: LAN trust (TrustState via blocking server_action one-shots), release notes (worker thread), Smart Selection editor, workspace roots. Roughly half the fields are transient interaction state (inline edit, choice menu, color picker, key capture, theme-preset debounce, three native inputs). server_action.rs: 11 synchronous no-Hello one-shot requests to server.sock. singleton.rs: mostly the terminal-client singleton and restore-child focus endpoint; the settings part is acquire/write_command/read_command. state.rs: settings_state.toml load/save. Flow of a key: scribe-common config.rs field+default -> model control -> values read -> apply write -> config.toml -> notify watcher -> ClientConfig::reload/ConfigReloadPlan (client) and ConfigReloaded (server) -> consumer. The window runs in the terminal client process (open_or_focus_settings) or standalone via --settings.

## client-settings-key-table-1: One setting is declared in 4-6 string-keyed places, and a missed write arm reports "Saved"

- **Lane:** maintainability (change amplification / duplicated source of truth)
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 4/5, confidence 5/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-client/src/settings/model.rs:134-157 (toggle/stepper/choice constructors)`
- `crates/scribe-client/src/settings/model.rs:163-222 (keybinding_actions)`
- `crates/scribe-client/src/settings/values.rs:22-39 (current_value)`
- `crates/scribe-client/src/settings/values.rs:234-252 (keybinding_combos, serde-based)`
- `crates/scribe-client/src/settings/apply.rs:31-78 (apply_config_key; :74 silent fallthrough)`
- `crates/scribe-client/src/settings/apply.rs:275-313 (apply_terminal_key group router) and :364-434 (leaf)`
- `crates/scribe-client/src/settings/apply.rs:787-907 (apply_keybinding_field, 56 arms; :806 warn-and-Ok)`
- `crates/scribe-client/src/settings/apply.rs:355-362, 454-458, 621-625, 645-661 (hand-written enum token parsers)`
- `crates/scribe-client/src/settings/window.rs:8593-8764 (control_section and keybinding section lists)`
- `crates/scribe-client/src/settings/window.rs:1596, 4038, 4055, 4063 (section label strings used as layout anchors)`
- `crates/scribe-client/src/settings/mod.rs:86-96 (check_control_applies)`
- `crates/scribe-client/src/settings/window.rs:1368-1397 (commit)`

**Evidence**

Exhaustive literal count (production code only): model.rs has 72 distinct dotted keys, values.rs 75, apply.rs 81 with 137 occurrences (55 keys are typed twice inside apply.rs alone, once in a group router and once in the leaf match), and window.rs has 63 more occurrences for sections and special cases. A keybinding action is listed in model.rs, in a 56-arm setter in apply.rs and in window.rs section lists, while the read side already avoids its list through serde (values.rs:234-240 says this is to avoid 'a 50-arm getter that would drift from the apply path's setter'). Six enums are parsed by hand on write (agent policy, clipboard mode, prompt bar position, update channel, notify condition, timeout mode) but read through serde. Receipts: ab3e8676 (focus_follows_mouse) and 1bdb4144 each touched config.rs + apply.rs + model.rs + values.rs for one toggle; 058f1cfc and 30e0c834 touched config.rs + apply.rs + model.rs + window.rs for one shortcut; dffd85ad needed 5 files to remove one setting. coupling.txt: model/values/apply co-change 6 times per pair; churn 22/18/13 commits. The only cross-check, every_page_control_routes_through_apply, re-applies the current value and asserts only that no Err comes back. Dead input aliases with no remaining sender since the webview was deleted (4ddfa49b): claude_states., idle_prompt, appearance.prompt_bar_bg, update.channel.

**Why it matters**

Adding a setting means typing the same key in model.rs, values.rs, apply.rs (twice for appearance/terminal keys) and often window.rs. If the write arm is missed for a key under a new prefix, apply_config_key logs at debug and returns Ok (apply.rs:74); a keybinding action missing from the setter logs a warning and returns Ok (apply.rs:806). commit() then shows "Saved <label>." and the control does not change. The parity test cannot catch either case because it never checks that a write is observable. Section headings are matched by label text to place the Smart Selection panel and to hide the 16 ANSI rows, so rewording a heading moves or duplicates UI.

**What the auditor ruled out**

Read lat.md/settings.md (documents the three modules as 'ported 1:1' from the webview, no statement that the split is intended to stay), both docs/solutions settings entries, and all tests in mod.rs, apply.rs, values.rs and model.rs. Cross-checked by script that the 56 KeybindingsConfig fields, 56 model actions and 56 setter arms are identical today, so there is no live bug, only a missing guard. Rendering per ControlKind is already data-driven and is not part of this finding. Not tracked in .beads or specs/017.

**Proposed change**

1) Pin first: add a test in settings/mod.rs that, for every control on every page, writes a different value (flip, next option, other bound, #123456) and asserts current_value reads it back, plus a set/read round trip for all 56 keybinding actions. 2) New settings/fields.rs: struct Field { key: &'static str, read: fn(&ScribeConfig) -> Value, write: fn(&mut ScribeConfig, &Value) -> Result<(), String> } and a static FIELDS table, with helpers write_bool, write_num::<T>(range), write_enum::<T: DeserializeOwned> (serde tokens) and write_opt_color. current_value and apply_config_key both become a table lookup plus the four dynamic families (theme.ansi_*, ai_states.*, workspaces.badge_colors.*, keybindings.*) and the structural commands (add_root, remove_root, reset_badge_colors, smart_selection). 3) Replace the 56-arm keybinding setter with the serde map round trip values.rs already uses. 4) Unknown key or action returns Err instead of Ok (the one deliberate tightening; no existing key is affected). 5) Replace apply_settings_change(&str) with apply_change(key, &Value) so commit() stops serializing to JSON and reparsing. 6) Optional follow-up: carry section on Control and delete the window.rs section tables.

**Pinned by**

Existing: settings::parity_tests::every_page_control_routes_through_apply, keybinding_page_covers_all_actions, apply::tests::* (9), values::tests::* (3), tests/e2e/visual/settings-entry.sh and settings-keybindings.sh. Needed: the write-is-observable characterization test from step 1, written before the refactor.

**Enables / depends on**

Makes client-settings-bounds-6 a one-line change per key (range lives on the Field). Removes ~700 lines of apply.rs and most of values.rs.

**Reviewer: what was re-checked**

I re-read apply.rs, values.rs, model.rs, mod.rs and the cited window.rs ranges, and the duplication is real. One toggle is typed in model.rs, values.rs and twice in apply.rs (group router apply.rs:281-293, leaf :370-430). A keybinding action is typed in model.rs:163-222, a 56-arm setter (apply.rs:815-904) and the window.rs section lists (:8683-8747), while the reader already uses serde (values.rs:234-252). The stat for ab3e8676 shows config.rs + apply.rs + model.rs + values.rs; 058f1cfc and 30e0c834 show config.rs + apply.rs + model.rs + window.rs; dffd85ad shows five source files. churn.txt gives model 22, apply 18, values 13, and coupling.txt gives 6 per pair. The parity test (mod.rs:87-95) re-applies the current value and only checks for no Err. The two silent-Ok paths exist at apply.rs:74 and :806, and commit() then prints "Saved <label>." (window.rs:1359, 1380-1382). Section labels are used as layout anchors at window.rs:1596 and around :4038-4063. The six hand-written enum parsers are at apply.rs:255-261, 355-362, 454-458, 621-625, 645-661. Nothing in .beads/interactions.jsonl, specs/017 or specs/022 tracks this, and lat.md/settings.md states no intent to keep the three-way split.

**Reviewer: corrections**

The title overstates the silent "Saved" case. A missed write arm under an existing prefix returns Err (apply.rs:114, 311, 430, 627, 666, 730), which the parity test catches and the UI reports as "was not saved". A missed read arm returns Null and fails the assert at mod.rs:109. Only two cases are silent: a key under a new top-level prefix, and a keybinding action missing from the setter. The round-trip-on-current-value test also misses a third class the finding does not name: an arm that writes the wrong field.

My literal counts for production code differ slightly: values.rs has 78 distinct keys (not 75); apply.rs has 92 distinct and 157 occurrences with 60 typed twice (not 81/137/55), because I count prefix literals such as "appearance.". model.rs at 72 matches. window.rs has 37 distinct and 70 occurrences.

Two omissions. apply_settings_change has a second caller outside the crate, crates/scribe-test/src/terminal_image_settings.rs:265, so step 5 changes a pub API used by the harness. And a keybinding action has a further mirror the finding does not count: the Bindings struct in keybindings.rs, which check-parity-inventory.sh:510-518 checks against the inventory doc.

**Reviewer: assessment of the proposal**

The proposal works, and I found no ratchet coupling: neither tools script reads settings/*.rs.

- **Step 3 (serde round trip for the keybinding setter):** safe. All 56 KeybindingsConfig fields carry only serde(default = ...), with no skip_serializing_if or alias, and KeyComboList always serializes as an array. Because the struct has no deny_unknown_fields, the new setter must check the action exists in the map before inserting, or an unknown action is dropped silently again.
- **Step 2 (FIELDS table):** a rewrite of about 900 lines that write the user's config.toml. The special cases must stay as custom write fns: theme.preset clearing config.theme, theme.* seeding a custom theme, prompt_bar_font_size wrapping in Some, participant_limit mapping 0 to None, check_interval_hours multiplying by 3600, and the AiIntegrationToggle::new wrappers. Error strings change, but no E2E script asserts them.
- **Step 5:** must also update the scribe-test caller.

A smaller change gets most of the payoff: (a) the write-a-different-value-and-read-back test over every control and all 56 actions; (b) Err for unknown key or action; (c) the serde keybinding setter; (d) have the apply group routers chain "not mine" results the way values.rs does, which removes the roughly 55 doubled literals without a new table. That is under a day and removes every silent-drift path. The full table then becomes optional and can be judged on line count alone.

I marked it safely automatable because apply_config_key and current_value are pure functions over ScribeConfig, so cargo test validates the change fully once the step-1 test exists. That holds only if step 4 (the Ok-to-Err tightening) and the alias removal are landed as separate, explicitly behavior-changing commits, and step 6 (window.rs sections) is left out, since it needs the visual E2E.

## client-settings-ui-thread-blocking-2: Settings server actions block the GPUI thread that also paints every terminal window

- **Lane:** stability (concurrency & lifecycle: blocking calls on the UI thread)
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk medium
- **Auditor scores:** Severity 3/5, Likelihood 4/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/settings/window.rs:110 (SERVER_ACTION_TIMEOUT = 3s)`
- `crates/scribe-client/src/settings/window.rs:117-120 (PENDING_PAINT_DELAY, 'before starting a blocking server action')`
- `crates/scribe-client/src/settings/window.rs:2723-2732 (after_paint)`
- `crates/scribe-client/src/settings/window.rs:2797-2805 (enable_env_persistence)`
- `crates/scribe-client/src/settings/window.rs:2983-3011 (refresh_trust, 4 sequential round trips)`
- `crates/scribe-client/src/settings/window.rs:3036-3104 (remove/revoke/trust status fns)`
- `crates/scribe-client/src/settings/window.rs:3111-3190 (run_action, perform_action)`
- `crates/scribe-client/src/settings/window.rs:1436-1438 (select_page auto-refresh on first Remote visit)`
- `crates/scribe-client/src/settings/window.rs:2740-2762 (load_releases, the one off-thread action)`
- `crates/scribe-client/src/settings/server_action.rs:36-49 (try_request_update_check)`
- `crates/scribe-client/src/main.rs:4639-4683 (open_or_focus_settings, in-process window)`
- `crates/scribe-client/src/settings/window.rs:1368-1397 (commit) with crates/scribe-common/src/config.rs:2358-2374 (write_atomic fsync)`

**Evidence**

after_paint runs its closure through cx.spawn + settings.update, which is the foreground executor. perform_action then calls the synchronous std UnixStream helpers in server_action.rs with a 3 s read timeout each: check for updates (1 round trip), keystore preflight (1), trust refresh (4 in sequence), and remove/revoke/trust-network (1 write + the same 4). The design is acknowledged in the code: the pending status line is painted first precisely because the next step blocks. That was inherited from the standalone settings process (server_action.rs:3-9: 'has no Tokio runtime'). Since the window now opens inside the terminal client (main.rs:4644-4648: 'GPUI is multi-window in one process'), the blocked thread is the one that paints and takes input for every terminal window. Only load_releases was moved to a worker thread ('without blocking the GPUI thread'). Server side, a manual update check performs a real HTTPS request and may take up to MANUAL_CHECK_TIMEOUT = 20 s (updater.rs:103); the tailscaled LocalAPI request has a 5 s timeout (tailnet.rs:47). Both exceed the client's 3 s.

**Why it matters**

Trigger paths: (a) clicking 'Check for updates' freezes all terminal windows for the duration of the server's GitHub request, and reports a false 'Update check failed' if that takes more than 3 s; (b) the first visit to the Remote page auto-runs the trust refresh, so a slow or hung tailscaled freezes the client for up to 3 s on GetRemoteEnv, and an unresponsive server for up to 12 s; (c) remove/revoke can reach 15 s; (d) the keystore probe waits on an OS keychain or Secret Service prompt. Secondary: every commit() does a config read + parse, a full TOML write with fsync, and a second read + parse on the same thread, once per stepper click or key repeat; 7468420b already had to debounce theme-preset cycling to defer persistence.

**What the auditor ruled out**

Confirmed the closure runs on the foreground executor (cx.spawn on Context<Self>, then entity update). Confirmed the in-app path does not spawn a separate process (main.rs:4653-4657). Checked lat.md/settings.md: it documents the worker only for ListReleases (line 206) and says nothing about the other actions being intentionally synchronous in-process. Freeze durations are derived from the timeouts in the code, not measured. Not in .beads or specs/017.

**Proposed change**

Generalize the load_releases shape into one helper on SettingsWindow: run_server_action<T: Send + 'static>(cx, work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static), using cx.background_executor().spawn for work and settings.update for done. Split refresh_trust into fetch_trust() -> Result<TrustState, ()> (pure, off-thread) and apply_trust(result). Each *_status function becomes an off-thread request followed by an on-thread status update. Add action_in_flight: Option<String> so a second click, or a second flip of the gated env-persistence toggle, is ignored while one is pending. Once off-thread, raise the update-check read timeout to cover the server's 20 s bound. Leave commit() synchronous in the first step.

**Pinned by**

tests/e2e/visual/settings-trust.sh (asserts GetLanEnv, ListTrustedNetworks and ListTrustedDevices on the wire and the rendered lists), tests/e2e/func/env-persistence.sh, server_action::tests (response parsing). Needed: a unit test for fetch_trust's fail-closed composition, and a test that an action started while another is in flight is refused.

**Enables / depends on**

Removes PENDING_PAINT_DELAY as a correctness device. Easier after client-settings-transient-state-3 if the in-flight flag lives with the other transient state.

**Reviewer: what was re-checked**

The code states the design itself at window.rs:2717-2722: "Every server action here is a blocking round trip on the UI thread". after_paint (:2723-2732) runs the closure via cx.spawn and settings.update, which is the foreground executor. perform_action (:3144-3190) calls the synchronous std UnixStream helpers in server_action.rs (:36-49, :157-167) with SERVER_ACTION_TIMEOUT = 3 s (:110). refresh_trust makes four sequential round trips (:2984-2987), and remove, revoke and trust-network each add one write before it (:3036-3104). select_page auto-runs the refresh on the first Remote visit (:1436-1438). Only load_releases uses a worker thread (:2740-2762). The window opens in-process from the terminal client (main.rs:4658-4683), so the blocked thread is the one painting every terminal window. Server-side bounds exceed the client's 3 s: MANUAL_CHECK_TIMEOUT is 20 s (updater.rs:103, awaited at :150) and the tailnet request timeout is 5 s (tailnet.rs:47). commit() does load, save with fsync, and reload synchronously (apply.rs:22-27, config.rs:2358-2374, window.rs:1220-1232). lat.md/settings.md documents the worker only for ListReleases, and nothing in .beads or specs/017 tracks this.

**Reviewer: corrections**

Each read is capped at 3 s, so "freezes for the duration of the server's GitHub request" means at most 3 s per click, followed by a false failure line. The 12 s and 15 s figures need a server that accepts the connection but never answers; if the server is down, connect fails at once. In normal operation the trust and keystore round trips are local and take milliseconds; the check-for-updates click is the one that reliably stalls, for the length of an HTTPS request.

The keystore wait in (d) is server-side (handle_env_preflight awaits spawn_blocking at ipc_server.rs:12136), but the client still blocks up to 3 s waiting for the reply.

Impact is a bounded UI stall with no session or data loss, so severity is 2-3 rather than higher. The durations are derived from the timeouts in code, not measured, as the auditor says.

**Reviewer: assessment of the proposal**

The proposal is sound and follows the load_releases shape already in the file. The server_action functions are Send and synchronous, so they move to a worker unchanged. Three couplings need handling:

- **Stale preconditions.** trust_current_network_status checks self.trust before the request (:3072), and finish_env_preflight commits a config edit after the wait. Once these are asynchronous, the user can change page, click again or close the window in between. The in-flight guard is therefore required, not optional, and the completion must re-check its precondition.
- **Auto-refresh.** select_page currently returns early after scheduling the Remote refresh (:1437-1438); that stays correct.
- **Wire order.** tests/e2e/visual/settings-trust.sh asserts the four trust messages on the wire; keeping them sequential inside one worker closure preserves that.

Raising the update-check timeout toward 20 s is fine only once the call is off-thread. A smaller first step with most of the user-visible payoff: move only CheckForUpdates (the one action that always waits on the network) and the first-visit trust refresh off-thread, and leave the remove and revoke mutations for a second pass.

This cannot be validated without the GUI or the Docker visual E2E, since window.rs has no gpui::test coverage.

## client-settings-transient-state-3: Half of SettingsWindow's 52 fields are loose transient state with duplicated, diverging reset paths

- **Lane:** maintainability (god type / invariants in conventions)
- **Reviewer verdict:** Confirmed; value 4/5; effort L; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 4/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/settings/window.rs:339-445 (struct SettingsWindow)`
- `crates/scribe-client/src/settings/window.rs:1399-1444 (select_page)`
- `crates/scribe-client/src/settings/window.rs:2043-2064 (align_page_to_search)`
- `crates/scribe-client/src/settings/window.rs:6832-6843 (clear_choice_menu_state)`
- `crates/scribe-client/src/settings/window.rs:2454-2482 (dismiss_transient_state) and :8202-8221 (dismiss_choice_or_search)`
- `crates/scribe-client/src/settings/window.rs:6444-6459 (hover_preview) and :4244-4246 (displayed_theme)`
- `crates/scribe-client/src/settings/window.rs:2106-2145 (four 3-way matches on NativeInputTarget)`
- `crates/scribe-client/src/settings/window.rs:5733-5747, 6686-6698, 7669-7682 (three copies of the native input host)`
- `crates/scribe-client/src/settings/window.rs:561-581, 788-798, 974-983 (free fns taking &mut field clumps)`
- `crates/scribe-client/src/settings/window.rs:6705-6734 (toggle_choice_menu), :6871-6886 (toggle_color_picker), :1818-1825 (begin_capture)`

**Evidence**

27 of 52 fields hold transient interaction state: inline edit (7), choice menu incl. preview_theme (7), workspace-root input (4), key capture (2), theme-preset debounce (3), color picker (2), active_input and input_selection. The comments state the invariants ('at most one row is in edit at a time', 'At most one menu is open at a time') but they are kept by clearing fields one at a time: 147 direct touches of 11 of these fields in window.rs. Two concrete divergences found by reading: (1) leaving a page has two implementations. select_page flushes the pending theme preset, saves an open stepper or Smart Selection edit, resets focus_index and triggers the first-visit trust load for Remote; align_page_to_search (page change caused by search) does none of those, so a search that lands on Remote shows 'Trust state not loaded — use Refresh.' (2) Closing the choice menu has two implementations. clear_choice_menu_state clears preview_theme and choice_highlight; the Escape path (dismiss_choice_or_search + dismiss_transient_state) only takes open_choice, so preview_theme stays set and displayed_theme keeps rendering the hovered, unsaved preset after the menu is gone (assuming GPUI sends no hover-exit to a removed row; reasoned from code, not run). The clone report lists the native-input host three times, and the three (text, marked_range, error, FocusHandle) clumps are selected by four parallel matches. Helper functions already take these clumps as separate &mut parameters so they can be unit-tested without a window. Churn: window.rs has 47 commits since July, 16 with 'fix' in the subject; 96cf857c, 7468420b, 7a96afea and 0d633c51 are all in this cluster.

**Why it matters**

Any new overlay, page-switch trigger or close path has to remember which of roughly 20 fields to clear and in what order. A missed one leaves a stale menu, preview, capture row or edit on screen. This is the bug class behind the fix commits above, and two instances exist today.

**What the auditor ruled out**

Checked that cross-kind collisions are mostly unreachable because each page hosts only some overlay kinds (keybinding capture never shares a page with a choice or color control), so this is not a broad live defect. Checked the tests at window.rs:9039+: they cover the extracted free functions (e.g. escape_clears_choice_filter_then_menu_then_page_search) and cannot see preview_theme or the select_page/align_page_to_search difference. lat.md/settings.md describes the Escape order and the debounce, not field ownership. The color picker deliberately nests an inline hex field, so a flat 'one overlay' enum would be wrong.

**Proposed change**

Step 1 (S, fixes both divergences): one fn leave_page(&mut self, to: SettingsPage, window, cx) -> bool called by select_page and align_page_to_search, and make dismiss_transient_state call clear_choice_menu_state. Step 2 (M, mechanical): child modules under settings/window/ that own their state and expose methods, keeping fields private to the parent: ChoiceMenu { open, highlight, filter: InputField, scroll, preview } with close(); InlineEdit { control, field: InputField, original } with revert() and clear(); KeyCapture { action, error }; PresetDebounce { pending, generation, task } with replace/take/flush/discard; InputField { handle, text, marked_range, error } used three times, replacing the four NativeInputTarget matches with input_mut(target) and the three host copies with one render fn. Step 3 (optional): move the release, smart-selection, trust and workspace-root panels' impl blocks into sibling child modules; each already has disjoint fields and method sets.

**Pinned by**

window.rs tests escape_clears_choice_filter_then_menu_then_page_search, theme_preset_steps_settle_once_and_escape_discards, cancelling_an_inline_edit_restores_the_opening_value, releasing_inline_input_preserves_workspace_root_input; tests/e2e/visual/settings-theme-picker.sh, settings-entry.sh, settings-keybindings.sh, settings-trust.sh. Needed for step 1: a test that a search-driven page change runs the same exit steps as select_page, and that Escape clears the preview. Step 2 is behavior-preserving; step 1 intentionally changes the two divergent paths.

**Enables / depends on**

Gives client-settings-ui-thread-blocking-2 a home for the in-flight action state. No ratchet impact: tools/check-reachability.sh and check-parity-inventory.sh do not parse settings/window.rs.

**Reviewer: what was re-checked**

The struct at window.rs:339-445 has 52 fields, and the 27-field transient breakdown checks out: 7 inline edit, 7 choice menu including preview_theme, 4 workspace root, 2 capture, 3 preset debounce, 2 color, plus active_input and input_selection.

- **Divergence 2 holds in code.** Escape goes cancel_native_input (:2182-2190) to dismiss_transient_state (:2454-2482) to dismiss_choice_or_search (:8202), which takes only open_choice. The ChoiceMenu arm (:2470-2476) clears the marked range and active_input but not preview_theme or choice_highlight; clear_choice_menu_state (:6832-6843) clears both. preview_theme is otherwise cleared only by a hover-leave (:6456), and a removed row sends none, so displayed_theme (:4244-4246) keeps painting the hovered preset until the next menu open or page change. I reasoned this from the code and did not run it. choice_highlight is harmless, because toggle_choice_menu clears it on reopen.
- **Divergence 1 holds.** align_page_to_search (:2043-2064) has neither the first-visit trust load nor the save-or-veto step of select_page (:1399-1444), so search landing on Remote shows "Trust state not loaded — use Refresh." (:5879).
- **Duplication holds.** dups.txt lists the three native-input hosts (5733, 6686, 7669). The four parallel matches are at :2106-2145. The free functions taking loose &mut clumps are at :561-581, :788-798 and :974-983.
- **Churn holds.** churn.txt shows 47 commits for window.rs, and all four cited fix commits touch it.

Nothing tracks this in .beads or specs/017.

**Reviewer: corrections**

- fix-density.txt lists 15 fix commits for window.rs, not 16.
- In divergence 1, the missing preset flush is benign, because the debounce task still applies it. The stepper-save difference is mostly covered by the blur subscription (_edit_blur, :384-385), and focus_index is not relevant because search typing sets keyboard_navigation to false (:2101). What remains real is the missing trust load and a pending Smart Selection text edit that clear_inline_edit discards silently, where select_page would save it or veto the navigation.
- The missing trust load may be deliberate. align_page_to_search does call ensure_releases_loaded (asynchronous) but omits the blocking trust refresh, and it runs on every search keystroke. No comment says either way.
- The stale preview only occurs if the pointer was over a preset row when Escape was pressed.

**Reviewer: assessment of the proposal**

Step 1 as written has a trap. A shared leave_page that carries select_page's Remote auto-refresh into align_page_to_search would run four blocking round trips (finding 2) in the middle of search typing. The save-or-veto step also does not map onto search, because the query has already changed. So either land finding 2 first, or keep the trust load out of the search path and show the Refresh hint.

The Escape fix is two lines: clear preview_theme and choice_highlight in the ChoiceMenu arm, or call clear_choice_menu_state there. That is safe and independent of everything else.

Step 2 is feasible. The sub-structs keep disjoint borrows, and that need is why the free functions exist today. It is larger than stated: 147 field touches in a 9.8k-line file, the EntityInputHandler impl at :3324, and three input clumps that are not uniform (the choice filter has no error slot, the inline edit has an original value). Every window.rs test targets free functions, so those signatures must stay or the tests be ported. The behaviour of the result is only checkable through the Docker visual E2E. I would start with InputField and ChoiceMenu, the two clusters with a concrete bug and duplication, and defer the rest.

No ratchet impact: neither tools script reads settings/window.rs.

## client-settings-singleton-unwired-4: The settings singleton's receive side and settings-state save are never called

- **Lane:** stability (dead weight / documented behavior that does not exist)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 2/5, Likelihood 4/5, confidence 5/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/settings/singleton.rs:201-203 (acquire)`
- `crates/scribe-client/src/settings/singleton.rs:281-289 (send_focus_to_existing)`
- `crates/scribe-client/src/settings/singleton.rs:677-692 (read_command; only caller is the test at :899)`
- `crates/scribe-client/src/main.rs:17464-17498 (run_settings: listener held, never accepted on)`
- `crates/scribe-server/src/ipc_server.rs:6680-6709 (schedule_settings_shutdown_if_no_clients, quit_settings_process)`
- `crates/scribe-client/src/settings/state.rs:59-78 (save; zero callers) and :24-32 (SettingsState.open)`
- `crates/scribe-client/src/settings/window.rs:8871-8873 (state::load) and :8974-9027 (saved geometry handling)`
- `crates/scribe-client/src/settings/window.rs:3270-3273 (CloseWindow handler, no save)`
- `crates/scribe-client/src/settings/mod.rs:7-10 (module doc)`
- `lat.md/settings.md:264-274 and :692`

**Evidence**

grep over crates/: singleton::read_command has no production caller, and run_settings never accepts on the listener it gets from acquire(); it only holds it and drops it on exit. settings::state::save has no caller anywhere and no close or bounds hook writes geometry. So: (1) a second `scribe-client --settings` connects, writes a focus command that nobody reads, logs 'settings window already running; sent focus and exiting' and exits; the existing window is neither raised nor recentered. (2) The server's {"cmd":"quit"} sent after the last client disconnects is never read, so a standalone settings window outlives the app. (3) Settings window geometry is never persisted; state::load only ever sees a file written by the deleted GTK app, yet about 55 lines of window.rs plus tests validate and clamp it. (4) SettingsState.open is neither written nor read. lat.md/settings.md documents all four as working, and README.md:363 lists --settings as an entry point. The only test, focus_handoff_routes_second_launch_to_primary, drives accept + read_command itself, so it passes without the product doing either.

**Why it matters**

Deterministic for anyone using the --settings entry point twice, or leaving a standalone settings window open while quitting. Longer term, the code and docs describe a protocol with a live sender and no receiver, so the next change to SettingsWindowCommand or the server quit path will be 'verified' against a test that exercises only the library half. Low-probability tail: the unread connections sit in the listener's backlog, and both senders use a blocking connect with no timeout (the launcher while holding settings.lock, the server inside tokio::spawn).

**What the auditor ruled out**

Searched all crates for read_command, state::save, SettingsState, settings_state and settings_socket_path. Read run_settings and open_settings_window_at in full for an accept loop or bounds observer; there is none. Checked main.rs:4653-4657: skipping the singleton for the in-app window is deliberate and is not what is reported here. The in-app window dedupes through its WindowHandle and is unaffected. Not in .beads/interactions.jsonl or specs/017. tools/reachability-baseline.txt does not list these because the functions are pub items in the lib crate.

**Proposed change**

Needs a product decision between two small options. A (restore the documented behavior, about 60 lines): in run_settings, hand the listener to a thread shaped like start_terminal_focus_listener; on focus, activate the window and call recenter_settings_window with the anchor; on quit, cx.quit(). Call state::save from the CloseWindow handler and the titlebar close control, and drop the unused open flag. B (delete): make --settings open a plain window; remove acquire, send_focus_to_existing, write_command, read_command, SettingsWindowCommand, settings_lock_path, settings_socket_path, the server's quit_settings_process and its scheduler, state.rs, and the saved-geometry branch in settings_open_bounds; update lat.md/settings.md. Either way, replace the library-only test with one that goes through run_settings' listener.

**Pinned by**

singleton::tests::focus_handoff_routes_second_launch_to_primary (wire half only), tests/e2e/visual/settings-entry.sh and settings-anchor.sh (single launch). Needed: an E2E phase that launches --settings twice and asserts the first window is activated (option A) or that two windows exist (option B).

**Enables / depends on**

Must be decided together with client-settings-preflight-legacy-window-5: wiring quit (option A) without that fix makes a keystore probe from a standalone settings window close the window 250 ms later.

**Reviewer: what was re-checked**

- **Listener never read.** run_settings (main.rs:17464-17498) takes the listener from singleton::acquire, never accepts on it, and drops it after application().run returns. A grep across crates/ shows singleton::read_command (singleton.rs:677-692) is called only by the test at :899.
- **Second launch does nothing visible.** It writes a focus command (:281-289), logs "sent focus and exiting" (main.rs:17473) and exits.
- **Server quit has no reader.** quit_settings_process (ipc_server.rs:6692-6709) writes {"cmd":"quit"} to a socket that is never read.
- **Geometry is never saved.** settings::state::save (state.rs:59) has zero callers, and the CloseWindow handler (window.rs:3270-3273) only flushes the theme preset. state::load (window.rs:8871) can therefore only see a file left by the deleted GTK app. SettingsState.open is neither read nor written.
- **Docs describe all of it as working.** lat.md/settings.md:264-274 and :692, and settings/mod.rs:7-10.

Nothing in .beads or specs tracks this.

**Reviewer: corrections**

Exposure is lower than the auditor's 4. The product's own entry points (settings chord, palette row, status-bar gear) all open the window in-process and dedupe through the WindowHandle (main.rs:4658-4683). The standalone --settings path is reached only by a user typing the command (README.md:363, PRODUCT.md:29) and by the E2E entrypoint (docker/entrypoint-visual.sh:549). Call it 2.

Option B's deletion list is wrong and would break the terminal-client singleton. acquire_at, send_focus_to_existing, write_command and SettingsWindowCommand are shared with it: acquire_terminal (singleton.rs:206-215) goes through acquire_at and send_focus_to_existing (:288), and the test at main.rs:23787-23799 drives the terminal focus listener with write_command and SettingsWindowCommand::focus. Only the settings-specific items can go: acquire(), read_command, settings_lock_path and settings_socket_path, the server's quit_settings_process and its scheduler, state.rs (or just save and the open flag), and the saved-geometry branch.

The docs are stale in two more places. lat.md/settings.md says the client also sends quit on "Quit Scribe"; no client code does. It also says the primary holds the flock for the window's lifetime; the code drops it straight after bind (singleton.rs:251-268).

**Reviewer: assessment of the proposal**

Either option works once the deletion list is corrected, and the choice does need a product decision.

- **Option A (wire it up):** needs an accept thread, because the listener is non-blocking (singleton.rs:271). It should apply the same peer-UID check the terminal listener uses (verify_peer_uid, main.rs:16847). Wiring quit must be sequenced after finding 5, or a keystore probe from a standalone window makes the server close that window 250 ms later.
- **Option B (delete):** changes two behaviours. A second --settings launch opens a second window where it now exits silently. Users with a legacy settings_state.toml lose their saved size.

A strictly behaviour-preserving subset is possible: delete read_command and its test half, state::save, and the open field, and correct lat.md and the mod.rs doc. That removes the false documentation without deciding the product question. lat check must be run, because lat.md links to these symbols. There are no entries to update in tools/reachability-baseline.txt, since these are pub library items. The full change needs an E2E phase that launches --settings twice.

## client-settings-preflight-legacy-window-5: Settings keystore probe registers a phantom legacy window on the server

- **Lane:** stability (hand-mirrored protocol lists across crates)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 2/5, Likelihood 4/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/settings/server_action.rs:157-167 (try_request_env_preflight)`
- `crates/scribe-client/src/settings/window.rs:2797-2805 (enable_env_persistence) and :3164-3175 (ENV_PREFLIGHT_ACTION)`
- `crates/scribe-server/src/ipc_server.rs:5133-5154 (is_transient_first_frame)`
- `crates/scribe-server/src/ipc_server.rs:5181-5366 (establish_local_first_frame; :5364 fallthrough to handle_legacy_client)`
- `crates/scribe-server/src/ipc_server.rs:5800-5827 (handle_legacy_client)`
- `crates/scribe-server/src/ipc_server.rs:6807 and :7784 (EnvPreflight handled as a window message)`
- `crates/scribe-server/src/ipc_server.rs:6569-6574 (last-client disconnect schedules settings quit)`
- `crates/scribe-client/src/settings/server_action.rs:36-446 (11 one-shot request fns)`

**Evidence**

The settings window sends ClientMessage::EnvPreflight as the first and only frame on a fresh socket, like its other ten one-shot actions. The server knows the other ten in two hand-kept lists (is_transient_first_frame and the arms of establish_local_first_frame); EnvPreflight is in neither. It therefore takes the `other => handle_legacy_client` arm: the connection is charged to the client pool, a new WindowId is created and a single-controller WindowShare is inserted into window_shares ('legacy client (no Hello), assigned window'), the message is dispatched and answered, and when the settings side closes the socket the normal window-detach path runs. For the length of the probe (which waits on the OS keystore) the server has a window that does not exist: it is visible to anything that enumerates window_shares, such as ListWindows for the CLI and agent API. With no terminal window connected, its detach is a 'last client disconnected' event and schedules the settings quit message. On the client, the 11 request functions repeat the same connect / set timeouts / write frame / read frame preamble and all return Result<_, String>.

**Why it matters**

Every 'Persist environment' enable and every 'Check keystore availability' click takes this path. The set of one-shot actions lives in three places (client senders, server classifier, server dispatcher); the classifier's own doc comment says a missed arm is 'merely charged to the client pool', but a missed dispatcher arm creates a window. The next settings action added on the client side alone gets the same treatment without any test failing.

**What the auditor ruled out**

Read establish_client_window:5050-5068 to confirm a local no-Hello EnvPreflight reaches establish_local_first_frame rather than being refused; needs_established_window (5114-5122) does not list it. lat.md/server.md:1650 documents EnvPreflight as 'plumbed through the window dispatcher', which describes the handler but does not address the sender being a windowless socket. The probe does return the right answer, so this is a side-effect defect, not a functional failure. I did not trace every reader of window_shares, so the visible impact beyond ListWindows and the last-client hook is unverified. Not in .beads or specs/017.

**Proposed change**

Server (wire format unchanged): add ClientMessage::EnvPreflight to is_transient_first_frame and an arm in establish_local_first_frame that calls handle_env_preflight(writer) and returns None; keep the window-dispatch arm for registered clients. To remove the three-way mirror, add ClientMessage::is_local_one_shot(&self) -> bool in scribe-common/protocol.rs as the single list, use it in is_transient_first_frame, and add a server test that every message for which it is true is answered without inserting into window_shares. Client: collapse server_action.rs onto two helpers, send_one_shot(msg, timeout) -> Result<UnixStream, String> and round_trip(msg, timeout) -> Result<ServerMessage, String>, which debug-assert is_local_one_shot. If protocol.rs gains a method, check tools/check-reachability.sh still parses the ServerMessage/ClientMessage enums (the method goes in an impl block, not the enum body).

**Pinned by**

server_action::tests (parse_env_preflight_response_*), tests/e2e/func/env-persistence.sh. Needed: a server test that a no-Hello EnvPreflight gets one EnvPreflightResult and leaves window_shares empty.

**Enables / depends on**

Prerequisite for option A of client-settings-singleton-unwired-4.

**Reviewer: what was re-checked**

The settings client sends EnvPreflight as the only frame on a fresh socket (server_action.rs:157-167). The server's is_transient_first_frame (ipc_server.rs:5133-5154) lists 17 variants without it, needs_established_window (:5114-5122) does not refuse it, and establish_local_first_frame has no arm for it. A grep shows EnvPreflight in ipc_server.rs only at :6807 and :7784, both in window dispatch. It therefore reaches `other => Some(handle_legacy_client(...))` (:5364). That function creates a WindowId, inserts a single-controller WindowShare (:5806-5819), logs "legacy client (no Hello), assigned window", and dispatches to handle_env_preflight (:12136), which awaits the keystore probe while the window stays registered. When the socket closes, the normal detach path runs, and if no other client is connected it schedules the settings quit (:6571-6574).

The other ten server_action senders are all in the transient list. The comment at :5130-5132 claims a missed arm is "merely charged to the client pool"; that is true for a miss in the classifier, but false for a miss in the dispatcher, which is the case here.

lat.md/server.md:1650 documents only the window-dispatcher arm. Nothing in .beads or specs/017 tracks this.

**Reviewer: corrections**

Impact is small. The probe returns the right answer; the phantom window lives only for the length of the probe and holds no sessions; the quit it can trigger has no reader today (finding 4). Like the auditor, I did not trace every reader of window_shares, so the effect beyond ListWindows and the last-client hook is unverified. The practical weight is the three-way hand mirror, not a live failure.

One of the eleven client functions is dead: request_trigger_update (server_action.rs:81) has no caller in crates/, only a doc reference at :409.

This behaviour predates the GPUI rebuild; server_action.rs was ported verbatim from the GTK settings app.

**Reviewer: assessment of the proposal**

The server-side fix is correct and minimal: add EnvPreflight to is_transient_first_frame and add an arm in establish_local_first_frame that calls handle_env_preflight(writer) and returns None. The handler needs only the writer. Keep the window-dispatch arm for registered clients. The wire format is unchanged, and the transient pool is the right home for a user-triggered probe.

ClientMessage::is_local_one_shot in protocol.rs is safe for the ratchets, which read only the enum bodies (check-reachability.sh:247, check-parity-inventory.sh:497-508) and so ignore an impl method. It only removes the mirror if establish_local_first_frame is also tested against it. The proposed test — every such message answers without inserting into window_shares — is what gives it teeth; without it the method is a third list.

Collapsing server_action.rs onto two helpers is routine and can be skipped. Those functions change rarely, and the parity script keys off main.rs's dispatch_server_message, not this file.

I marked it not safely automatable because the fix deliberately removes a server side effect, so it is not behaviour-preserving. The server arm plus its test is still fully checkable by cargo test.

## client-settings-bounds-6: Numeric ranges are repeated in model, apply and config, and already disagree

- **Lane:** maintainability (duplicated source of truth)
- **Reviewer verdict:** Partially confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 3/5, confidence 5/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-client/src/settings/model.rs:258-274, 309, 316, 369, 468, 490, 497-499 (stepper bounds)`
- `crates/scribe-client/src/settings/apply.rs:178, 182, 186, 190, 203, 343, 450, 462, 616, 704, 712 (clamps)`
- `crates/scribe-common/src/config.rs:293-301 (AppearanceConfig::clamped)`
- `crates/scribe-client/src/settings/window.rs:2958-2962 (step)`
- `crates/scribe-client/src/settings/window.rs:817-843 (numeric_inline_value)`

**Evidence**

Eleven keys carry the same range in two or three places: scrollbar_width, tab_bar_padding, status_bar_height, tab_height, focus_border_width, prompt_bar_font_size, indicator_height, remote.port, remote.lan.port, update.check_interval_hours, and clipboard.max_write_bytes (a literal 536_870_912 in model.rs beside the CLIPBOARD_MAX_WRITE_BYTES_CEILING constant in apply.rs). They have drifted: font_size is 6..48 in the stepper, 4..72 in clamped(), unclamped in apply; scrollbar_width is 2..20 in the stepper and apply but 0..20 in clamped(). Another six (font weights, line_padding, scrollback_lines, notifications.timeout_secs, pulse_ms, timeout_secs) are bounded only in the model. lat.md/settings.md:230 describes the port clamp as 'the same range the webview stepper enforces', i.e. two copies by design.

**Why it matters**

step() computes (current + delta).clamp(min, max) with the model's bounds. A config value that the loader accepts but the stepper's range excludes moves the wrong way: font_size = 60 in config.toml, press '+', and 48 is written; scrollback_lines = 5,000,000, press '+', and 1,000,000 is written. Changing a range later means finding every copy, and nothing ties them together.

**What the auditor ruled out**

Checked whether the app itself writes out-of-stepper values: zoom does not persist font_size, so the trigger is a hand-edited or older config only. Checked numeric_inline_value: exact entry rejects out-of-range input with a message, which is consistent; only stepping is wrong. A narrower UI range than the file format may be intended; the defect is the direction of the step and the repeated literals, not the narrower range.

**Proposed change**

Make the stepper's bounds the only client-side range: apply looks up the control's Stepper { min, max } for the key (or, after client-settings-key-table-1, reads the range from the Field) instead of repeating literals, and model.rs takes the clipboard ceiling from the scribe-common constant. In step(), when current is already outside [min, max], never move against the pressed direction: next = if delta > 0 { (current + delta).min(max).max(current) } else { (current + delta).max(min).min(current) }. Where clamped() should agree with the UI (scrollbar_width, focus_border_width), export the range as a const from scribe-common/config.rs and use it in both.

**Pinned by**

window.rs tests numeric_inline_entry_parses_finite_bounded_json_numbers and numeric_inline_entry_applies_to_integer_and_float_settings; tests/e2e/visual/settings-entry.sh (font-size phase). Needed: a unit test that step() from an out-of-range value never moves opposite to the pressed direction, and one asserting each clamped key's apply range equals its control's bounds.

**Enables / depends on**

Trivial once client-settings-key-table-1 lands; can also be done alone.

**Reviewer: what was re-checked**

The facts hold. Eleven keys repeat a range between model.rs and apply.rs:

- scrollbar_width: model.rs:270, apply.rs:178, and config.rs:298 with a different lower bound (0 against 2).
- tab_bar_padding, status_bar_height, tab_height: model.rs:271-273, apply.rs:182-190.
- focus_border_width: model.rs:274, apply.rs:203, config.rs:299.
- prompt_bar_font_size: model.rs:309, apply.rs:450.
- indicator_height: model.rs:316, apply.rs:462.
- remote.port and remote.lan.port: model.rs:497 and :499, apply.rs:704 and :712.
- update.check_interval_hours: model.rs:468, apply.rs:616.
- clipboard.max_write_bytes: the literal 536_870_912 at model.rs:369 beside CLIPBOARD_MAX_WRITE_BYTES_CEILING at apply.rs:343.

font_size is 6..48 in the stepper (model.rs:258), 4..72 in clamped() (config.rs:296), and unclamped in apply (apply.rs:130-133). step() (window.rs:2958-2962) clamps current + delta to the model's bounds, so from an out-of-range value a press can move against its direction: 60 with "+" writes 48.

The maintainability claim is weak. git log -G over the clamp and bounds literals shows they have only ever changed when a setting was added or removed (3ca897f3, 0aba01cf, dffd85ad, 6ed13eb6), never because a range was retuned. That amplification is already counted in key-table-1. The "disagreement" between the UI range and the loader's range is not shown to be unintended, and the auditor concedes a narrower UI range may be deliberate.

**Reviewer: corrections**

The apply-side clamps were written as defence against a hand-crafted webview IPC message (apply.rs:320-323, :681-683; lat.md/settings.md:230). That boundary no longer exists: the only callers are the in-process window and scribe-test (terminal_image_settings.rs:265). So the second copy is closer to dead defence than a live second source of truth.

The wrong-direction step needs a hand-edited or older config holding a value outside the stepper's range. Nothing in the app writes such a value.

This is a sub-case of key-table-1 plus one small step() bug, not an independent source-of-truth problem.

**Reviewer: assessment of the proposal**

The step() fix is correct as written, worth doing alone, and unit-testable if the arithmetic is pulled into a free function. It deliberately changes behaviour. Taking the clipboard ceiling from the scribe-common constant in model.rs is trivially safe.

I would not make apply look up the control's Stepper bounds. That makes the config-write layer depend on the UI model (page_controls allocates every page's Vec on each lookup). It would also start clamping keys apply leaves unclamped today, such as font_size and scrollback_lines, to the UI range, which changes what the scribe-test caller and any future non-UI writer can persist. If key-table-1 lands, the range belongs on the Field; until then, leave the apply clamps alone.

Exporting shared range constants for scrollbar_width and focus_border_width needs a decision on which range is right (0 or 2 as the lower bound) before it is a refactor.

## Examined and found sound

- Per-control rendering is already data-driven: render_value_widget (window.rs:6286-6304), activate_target (1917-1933) and adjust_target (1966-1991) each match once on ControlKind; a new control of an existing kind needs no render code.
- model::gate (model.rs:542-558) is a single table shared by dimming, the stated reason and the keyboard traversal filter, as its comment claims.
- save_config/write_atomic (config.rs:2333-2374) writes through a temp file with fsync and rename; a config that fails to parse makes apply_settings_change return Err before any save, so a broken file is never overwritten with defaults.
- Whole-file TOML rewrite that drops unknown keys looked like data loss but is deliberate and tested (config.rs:2739 legacy_tab_width_parses_and_is_dropped_on_save). Side effects (comments lost, every default written out) are real but accepted; not reported.
- The in-app settings window skipping the cross-process singleton is documented intent (main.rs:4653-4657, lat.md/settings.md:688) and dedupes through its WindowHandle.
- singleton::acquire_at (singleton.rs:224-267): flock serializes bind-or-connect and is released before the window lifetime; stale-socket reclaim, 4 KiB line cap and peer checks are covered by 13 tests.
- values::keybinding_combos (values.rs:241-252) reads through serde instead of a 56-arm getter; this is the pattern the write side should copy, not a problem.
- The three chrome-geometry settings from docs/solutions/conventions/settings-controls-need-runtime-consumers.md now have consumers (window_chrome.rs:50,71; client config.rs:129-135 CHROME_GEOMETRY_CHANGED) and tab_width was retired (dffd85ad).
- Typed numeric entry from docs/solutions/conventions/settings-parity-must-cover-input-semantics.md is implemented (numeric_inline_value, window.rs:817-843; 7a96afea).
- Theme-preset debounce (window.rs:561-581, 2886-2938): the generation counter correctly stops a superseded timer from applying; flush on navigation and discard on Escape are consistent.
- load_releases (window.rs:2742-2762) runs the blocking request on a worker thread and returns through a oneshot; correct, and the model for finding 2.
- refresh_trust keeps the two replies that gate the 'Trust it' control fallible so a transport error cannot show a false 'not trusted' (window.rs:2983-3011; fix 4ab74154).
- SettingsColors::resolve ignoring the config (window.rs:279-310) is intentional: the settings chrome must not change while the user edits the terminal theme.
- The settings window has no config watcher, so values edited elsewhere display stale until the next commit; each commit reloads from disk first, so there is no lost update. Minor, not reported.
- reload() rebuilds the static 190-entry preset cache on every commit (window.rs:1230); wasteful but cheap, not reported separately.
- release_notes.rs, smart_selection_editor.rs and mobile_app.rs are pure logic modules with their own tests and no shared mutable state.

## Not covered

Nothing was built or run (rubric); every finding is from reading code and git history. Read only in outline, not line by line: the GPUI element bodies in window.rs for the ANSI palette and terminal preview (4121-4308), release panel (4309-4790), Smart Selection panel (4792-5505), workspace-root rows (5507-5788), choice/color/stepper/keybinding widgets (6306-7690 apart from the state-changing methods cited), the EntityInputHandler impl (3324-3456), window frame and resize code (3458-3660), accessibility handlers (8334-8395) and the test module (9039-9782, names only). singleton.rs peer-verification and focus-endpoint internals (392-670, 695-818) were outlined only; they serve the terminal client, not settings. Runtime consumers were verified only for the three chrome-geometry keys, not for all ~112 config-backed controls, so an inert setting elsewhere would not have been found. The preview_theme-after-Escape case in finding 3 depends on GPUI not delivering hover-exit to a removed element, which I reasoned about but did not execute. For finding 5 I did not trace every reader of the server's window_shares, so the phantom window's visible effects beyond ListWindows and the last-client hook are unconfirmed. The other config writers outside settings (main.rs:21351, clipboard.rs:259, profiles.rs) and their unlocked read-modify-write were noted but not audited.
