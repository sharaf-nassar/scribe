# Audit findings: common-protocol

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

crates/scribe-common is the shared vocabulary crate (21 modules, 16.5k lines). protocol.rs (5,256 lines) holds two internally tagged serde enums, ClientMessage (62 variants, lines 895-1378) and ServerMessage (79 variants, 1422-2031), plus ~70 payload types and also non-wire logic: Beads board types (387-665), CI run state and its retention policy (666-823), workspace-tree editing algorithms (2071-2396), prompt-state fold, and peer-downgrade helpers (2557-2614). 46% of the file (2832-5256) is an inline test module. All wire encoding is named MessagePack (rmp_serde::to_vec_named) with a 4-byte length prefix (framing.rs); compatibility is by serde(default) fields plus per-feature capability bools on Hello (13) and Welcome (10). There is no version identity on the local socket; REMOTE_PROTOCOL_VERSION (14) gates remote transports only. config.rs (2,786 lines) is the TOML schema: ScribeConfig with 10 tables, 31 structs, 29 hand-written Default impls, ~90 default_* fns, a 56-field KeybindingsConfig, load/save with atomic write, a process-global snapshot cache, theme resolution. ids.rs: three UUID newtypes via macro. error.rs: one crate-wide ScribeError (14 variants, 8 of them {reason: String}). screen_replay.rs: snapshot to ANSI to zstd replay with a bounded inflate. agent.rs, hook.rs, ai_state.rs: agent API, hook events, provider table. socket.rs, app.rs: per-flavor paths. macos_launchd.rs: launchd slot management (macOS only). State owned by this crate is small: the config snapshot cache and the app identity OnceLock; everything else is types and pure functions.

## common-protocol-1: Client IPC reader treats a recoverable decode failure as fatal, while the server skips it; this is the root of the capability-bit and legacy-shim pattern

- **Lane:** stability (wire evolution / error design (lenses 5, 6))
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Severity 3/5, Likelihood 3/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-common/src/framing.rs:26-47 (read_message; doc says a Deserialization error is recoverable because the whole payload was consumed)`
- `crates/scribe-client/src/main.rs:19872-19873 (run_reader: read_message(...).await.map_err(|error| error.to_string())? ends the connection on any error)`
- `crates/scribe-server/src/ipc_server.rs:5076-5081 (pre-Hello loop: skips undecodable frame)`
- `crates/scribe-server/src/ipc_server.rs:6370-6375 (run_client_message_loop: skips undecodable frame)`
- `crates/scribe-server/src/mirror_stream.rs:129 (skips undecodable frame)`
- `crates/scribe-common/src/protocol.rs:212-232 (LegacyLogin: shim that exists only because the client reader dies on a frame it cannot decode)`
- `crates/scribe-common/src/protocol.rs:2576-2614 (make_pi_provider_compatible, make_background_wait_compatible)`
- `crates/scribe-common/src/error.rs:43-47 (ScribeError::Deserialization)`

**Evidence**

The framing contract (framing.rs:26-29) says a decode failure leaves the stream aligned and is recoverable. Commit b8467a5c (2026-08-01, 'fix: skip undecodable IPC message frames') applied that to the server only; its stat touches framing.rs and ipc_server.rs, not the client. The client line dates from 3ca897f3 (2026-07-28) and was never updated: it stringifies every error and returns, so the supervisor redials. lat.md/protocol.md:764 records the consequence as an observed incident: a window built before login_name was removed 'reconnected, was sent the same roster, and reconnected again' on the dev install. Three compatibility fixes of this exact class since August: 459a4f00 (Pi provider downgrade), 8b6eb595 + f465d6d0 (WaitingForBackground downgrade), b3cff891 (LegacyLogin). Gating is by convention and is applied unevenly: IconTitleChanged (00f4e179, Aug 10) and IssueFocused (a0925513, Aug 18) were added with no Hello capability, so a pre-August client attached to a newer server dies on the first OSC 1 title. dist/debian/postinst:1084-1121 has four paths that leave an old client running against a new server (deferred cold restart, Vulkan probe failed, client could not be stopped, existing client still running).

**Why it matters**

Trigger: server is upgraded (hot handoff) while a client window from the previous build stays up; the server sends any ServerMessage variant, nested enum value or struct shape that build cannot decode; run_reader returns Err; the IPC supervisor redials; attach replays the same state; the same frame arrives again. The window loops until relaunched (PTYs survive on the server). The maintainability cost follows from it: because one unknown frame is fatal, every additive push message needs a Hello bool, a stored per-connection flag, a server-side gate and often a downgrade function, and a removed field needs a permanent writer-side shim.

**What the auditor ruled out**

Checked whether client fatality is deliberate: lat.md/protocol.md:17 and lat.md/server.md:23-25 describe the skip policy for the server only; no lat.md or comment states the client should fail closed, and lat.md/protocol.md:764 describes the client behaviour as a fact that forced LegacyLogin, not as a design choice. b8467a5c's message keeps 'remote authorization failures fail-closed', which applies to preambles, not to the post-Welcome stream. Checked cancel-safety of the framed read: both the client select (main.rs:18122-18126) and the server select (ipc_server.rs:6353-6359) tear the connection down on every other branch, so no partial frame is lost. Not in specs/017 dispositions; nothing in .beads/interactions.jsonl.

**Proposed change**

1) In framing.rs add `pub enum Frame<T> { Message(T), Undecodable(rmp_serde::decode::Error) }` and `pub async fn read_frame<T, R>(reader) -> Result<Frame<T>, ScribeError>` whose Err is only the unrecoverable cases (Io, oversize); keep read_message as a thin wrapper for one-shot callers. This moves the 'recoverable or not' rule out of three duplicated comments and into the type. 2) Switch the three server sites to read_frame (no behaviour change). 3) In client run_reader, on Frame::Undecodable after Welcome: warn with the decode error, bump a counter next to the existing unhandled-message counter, and continue; keep it fatal before Welcome on a remote transport. 4) Follow-up, optional: give forward-growing nested enums (AiState, AiProvider) a `#[serde(other)]` fallback so a new value does not cost a whole SessionList frame. After step 3, a push-only additive variant no longer needs a Hello bit.

**Pinned by**

Existing: framing.rs tests::write_server_message_gates_binary_pty_output_and_session_replay. Needed: a client test that feeds run_reader [Welcome, a named-msgpack map with type "FromTheFuture", PtyOutput] and asserts the third frame is dispatched and the connection stays up; a framing test that read_frame returns Undecodable and the next read_frame returns the following message.

**Enables / depends on**

Makes common-protocol-2 and common-protocol-4 cheaper: fewer future capability bits and a path to retiring shims. Lets the two never-constructed ScribeError variants (SessionNotFound, WorkspaceNotFound, error.rs:5-9) be deleted in the same pass.

**Reviewer: what was re-checked**

Re-read every cited site. framing.rs:26-29 documents a Deserialization error as recoverable (payload fully consumed). Client main.rs:19872-19873 does `read_message(&mut reader).await.map_err(|error| error.to_string())?`, so any decode error ends run_reader; it runs inside the select at main.rs:18122-18126, whose every branch tears the connection down, and the supervisor redials. The server skips at ipc_server.rs:5076-5081, 6370-6375 and mirror_stream.rs:129. b8467a5c's stat is framing.rs + ipc_server.rs + two lat files, no client file. lat.md/protocol.md:17 and lat.md/server.md:25-27 state the skip policy for the server only; lat.md/protocol.md:764 records the reconnect loop as an observed dev-install incident that forced LegacyLogin (protocol.rs:212-220, added in b3cff891, 2026-12-19). Uneven gating also holds: convert_metadata_event (ipc_server.rs:15109-15110) emits IconTitleChanged unconditionally, and compatible_message (ipc_server.rs:2424-2457) gates only Pi and background-wait. Nothing found in specs/017, specs/022 or .beads/interactions.jsonl. No documented intent says the client should fail closed after Welcome.

**Reviewer: corrections**

(1) Of the four postinst branches at dist/debian/postinst:1084-1121, the 'deferred cold restart' one leaves the old server running too, so it is old client with old server until approval; the other three are genuine old-client/new-server states. (2) An ungated push variant such as IconTitleChanged makes an old client drop and redial each time one is sent, not loop forever; the endless loop needs a frame replayed on attach (roster, SessionList). (3) ScribeError::SessionNotFound and WorkspaceNotFound are indeed never constructed (the only WorkspaceNotFound hits are WorkspaceTreeError), but deleting them is unrelated to this change.

**Reviewer: assessment of the proposal**

The direction is right, but 'skip any undecodable frame after Welcome' is too broad on the client. The reader correlates replies by order: main.rs:18128-18129 invalidates the pending-create-origin FIFO on teardown precisely because replies are matched against it, and main.rs:19900 waits on applied state. If a known reply or state frame (SessionCreated, SessionList, WorkspaceTree) has an undecodable body and is skipped, the FIFO shifts by one or the window sits with no session list, which is a silent desync and worse than a visible reconnect. Safer shape: have read_frame expose the frame's `type` tag (a minimal {type} probe of the consumed payload), skip only when the tag is not a known ServerMessage variant, and keep a known tag with a bad body fatal. Step 4 (#[serde(other)] on AiState/AiProvider) changes semantics for every match on those enums and should be a separate decision. Steps 1-2 alone (Frame type, server sites) are behaviour-preserving but carry almost none of the payoff. The benefit only reaches clients built after the change, so existing Hello bits cannot be dropped.

## common-protocol-2: Hello and Welcome are 14-field struct variants with no Default, so every capability bit edits ~15 literals in 8+ files

- **Lane:** maintainability (change amplification (lens 1))
- **Reviewer verdict:** Partially confirmed; value 3/5; effort M; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-common/src/protocol.rs:1100-1160 (ClientMessage::Hello, 13 capability/intent fields)`
- `crates/scribe-common/src/protocol.rs:1633-1694 (ServerMessage::Welcome, 10 capability fields)`
- `crates/scribe-common/src/protocol.rs:3185-3342 (workspace_transfer_/workspace_move_capability_defaults_for_old_peers: full Hello and Welcome literals plus per-test mirror enums)`
- `crates/scribe-server/src/ipc_server.rs:4907-4957 (claim_hello_window: 14-field destructure, flags scattered to queue atomics and HelloClaim)`
- `crates/scribe-test/src/daemon.rs:419-434 and 594-616 (full Hello literals)`
- `crates/scribe-client/src/main.rs:18059-18081 (the one production Hello literal)`

**Evidence**

Exhaustive count: `ClientMessage::Hello` appears 28 times in 9 files and `ServerMessage::Welcome` 41 times in 8 files; 15 full Hello literals outside scribe-common and 4 inside, 11 full Welcome literals outside and 7 inside, plus 18 hand-written mirror enums of older shapes in the protocol.rs test module and tests/e2e/fixtures/terminal-images/ipc.json. Eleven Hello fields were added between 2026-07-22 and 2026-12-21. Receipt: 117b0716 ('clear an answered LAN approval prompt', one new bool) touched 15 files including scribe-test/src/daemon.rs, ipc_fixtures.rs and workspace_transfer.rs with 1-3 lines each; the same three files appear in the stats of the ai_background_wait, tab_transfer, binary_output and workspace_move commits. coupling.txt: protocol.rs co-changes with scribe-test/src/daemon.rs 17 times, ipc_fixtures.rs 10, workspace_transfer.rs 7.

**Why it matters**

A struct variant cannot use `..Default::default()`, so each new field must be written at every construction site, including tests and harness code that do not care about it. The next capability (the pattern adds about two a month) repeats the 15-file edit, and each prior capability test must be touched again to add the new field to its 'new Hello' literal.

**What the auditor ruled out**

Checked whether the literals are deliberately exhaustive: only main.rs:19518 server_message_variant documents deliberate exhaustiveness (for variants, not fields). lat.md/protocol.md:185-190 describes the bits as additive serde-default fields and says nothing about literal exhaustiveness. Checked wire risk: this enum already carries struct payloads in newtype variants under the same internal tag (HookEvent(hook::HookEvent) at protocol.rs:1229, AgentResponse(AgentResponse) at 1736), which serialize as one map with the tag first, the same shape a struct variant produces. Checked the ratchets: both scripts parse variants with `^    ([A-Z][A-Za-z0-9]*)\s*(?:\{|\(|,)` (check-reachability.sh:170-178), which accepts `Hello(`.

**Proposed change**

In protocol.rs introduce `pub struct ClientHello { window_id, clipboard_gating, takeover, ... }` (derive Default, keep each field's current serde attribute and order) and `pub struct ServerWelcome { .. }` with `ServerWelcome::for_window(window_id)`; change the variants to `Hello(ClientHello)` and `Welcome(ServerWelcome)`. Order: (1) add a golden-bytes test for one fully populated Hello and Welcome against the current enum; (2) introduce the structs and swap the variants; (3) mechanical call-site update, with tests and scribe-test using `..ClientHello::default()`. Optionally add `ClientHello::claim_intent()` in common so the takeover/join_window pair is decoded to the three-state intent in one place instead of ipc_server.rs:4942-4948.

**Pinned by**

Existing protocol.rs tests old_hello_and_welcome_default_pi_provider_to_false, old_peers_ignore_new_pi_provider_and_binary_output_capability_fields, workspace_transfer_frames_remain_byte_compatible, hello_without_join_intent_defaults_to_false; plus the new golden-bytes test from step 1.

**Enables / depends on**

Independent of common-protocol-1, but together they reduce a new push message to: variant, producer, consumer.

**Reviewer: what was re-checked**

Re-read protocol.rs:1100-1160 and 1633-1694: both are struct variants with field-level #[serde(default)] under #[serde(tag = "type")] (protocol.rs:894, 1421). Reference counts hold: ClientMessage::Hello 28 times in 9 files, ServerMessage::Welcome 41 times in 8 files. claim_hello_window (ipc_server.rs:4907-4957) destructures 14 names and scatters them as described. The ratchet regex at check-reachability.sh:170-178 accepts `Hello(`, and check-parity-inventory.sh:497-508 uses the same parse. But a brace-matched scan of every site shows the full-literal counts are roughly double the truth, and the receipt commit shows the forced edits are small.

**Reviewer: corrections**

Full 14-field Hello literals: 10, not 19. Four are in protocol.rs tests (3099, 3222, 3302, 3385) and six outside (client main.rs:18059, ipc_server/tests/ci_delivery.rs:4, scribe-test daemon.rs:419 and 594, ipc_fixtures.rs:228, workspace_transfer.rs:99). Full Welcome literals: 12, not 18. Six are in protocol.rs tests (3122, 3242, 3322, 3405, 4390, 4441) and six outside (main.rs:22261, remote_connection/tests.rs:108, ipc_server.rs:5645, daemon.rs:2603, ipc_fixtures.rs:266, workspace_transfer.rs:392). The rest are `..` patterns or Legacy* mirror enums that a new field never touches. The newest field, lan_approval_dismiss, appears in 8 files. Welcome has 14 fields, 11 of them capability fields (not 10). 117b0716 did touch 15 files, but six are lat.md/specs/baseline; the edits forced purely by the literal shape were 5 lines across three scribe-test files, plus the protocol.rs tests. I did not recount the mirror enums.

**Reviewer: assessment of the proposal**

The swap is wire-neutral: an internally tagged newtype variant holding a struct serializes as the same named map (tag first, then fields) as a struct variant, and this enum already does that for HookEvent/AgentResponse. Ratchets keep working. The one-time cost is about 69 sites, including every `Welcome { window_id, .. }` pattern in the client reader (main.rs:19880-19886, 19973, 21209). The mirror enums and old/new compat tests stay, by design. Caveat on payoff: the full literals are a compile-time prompt forcing each harness (scribe-test daemon, fixtures) to decide whether to advertise a capability; with `..Default::default()` a new bit silently defaults to false in e2e harnesses, so coverage of new capabilities becomes opt-in. Keep the production literal (main.rs:18059) and the server Welcome constructor exhaustive, and use defaults only in tests. The per-capability saving is about ten compiler-guided one-line edits, so this is a convenience and conflict-reduction win, not a correctness one. Land the golden-bytes test first as proposed.

## common-protocol-3: Numeric config bounds are declared in three layers that already disagree, and only four keys are clamped on load

- **Lane:** maintainability (duplicated source of truth (lenses 1, 7))
- **Reviewer verdict:** Partially confirmed; value 2/5; effort M; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 4/5; effort M; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-common/src/config.rs:286-302 (AppearanceConfig::clamped: font_size 4-72, opacity 0-1, scrollbar_width 0-20, focus_border_width 1-10)`
- `crates/scribe-common/src/config.rs:2320 (load_config applies only AppearanceConfig::clamped)`
- `crates/scribe-common/src/profiles.rs:183 (import_profile, same single clamp)`
- `crates/scribe-client/src/settings/model.rs:257-274 (stepper bounds: font_size 6-48, scrollbar_width 2-20, tab_bar_padding 0-20, status_bar_height 8-48, tab_height 16-60)`
- `crates/scribe-client/src/settings/apply.rs:130-133 (font_size stored with no clamp)`
- `crates/scribe-client/src/settings/apply.rs:176-191 and 203 (scrollbar_width 2-20, tab_bar_padding, status_bar_height, tab_height, focus_border_width clamps)`
- `crates/scribe-common/src/config.rs:2014-2024 and 2121-2157 (AgentApiConfig: exported *_CEILING consts applied in Deserialize, the pattern that works)`

**Evidence**

Same key, three ranges: font_size is 4-72 on load, 6-48 in the settings stepper, and unclamped in the settings apply path; scrollbar_width is 0-20 on load and 2-20 in both settings layers. tab_bar_padding, status_bar_height, tab_height, line_padding, font weights and notification timeout are bounded only in the settings UI path (10 clamp sites in apply.rs, 17 stepper bounds in model.rs), so a hand-edited config.toml or an imported profile bypasses them and the client reads e.g. status_bar_height = 500 straight into chrome layout. The same file shows the single-source alternative: AgentApiConfig and ClipboardPolicyConfig clamp in their Deserialize impl against pub consts, and settings/apply.rs:343 reuses CLIPBOARD_MAX_WRITE_BYTES_CEILING. config.rs co-changes with settings/values.rs, model.rs and apply.rs four times each since mid-August.

**Why it matters**

Adding or retuning a bounded key means editing the load clamp (if anyone remembers it exists), the apply clamp and the stepper tuple; nothing ties them together, so they drift. The disagreement is user-visible: a value the file accepts cannot be reached or is silently changed by the next settings step.

**What the auditor ruled out**

Checked lat.md/settings.md:230-236 and :478: it states the port clamp is 'the same range the webview stepper enforces' as an intended invariant, and that apply.rs was 'ported verbatim', i.e. the duplication is inherited rather than designed. lat.md/common.md:144 documents the 8-32 prompt-bar range as applied 'when written through the settings stepper' only. docs/solutions/conventions/settings-parity-must-cover-input-semantics.md covers typed numeric entry, not ranges. No comment explains the 4-72 versus 6-48 difference.

**Proposed change**

In config.rs add one const per bounded key next to its default (e.g. `pub const FONT_SIZE_RANGE: RangeInclusive<f32>`, `STATUS_BAR_HEIGHT_RANGE`, `TAB_HEIGHT_RANGE`, `REMOTE_PORT_RANGE`), extend the existing clamp into `ScribeConfig::clamped()` covering every bounded key, and call it from load_config and import_profile. Then make settings/apply.rs clamp with the same consts and settings/model.rs build its stepper min/max from them. Decide the two disputed ranges explicitly (font_size, scrollbar_width) as part of the change.

**Pinned by**

Existing: config.rs tests agent_api_config_clamps_limits_and_tolerates_unknown_keys (pattern), settings/mod.rs tests. Needed: a table test asserting, for each bounded key, stepper bounds == config const == load clamp, and a load test with out-of-range values for tab_height/status_bar_height.

**Enables / depends on**

The settings-side half touches crates/scribe-client/src/settings, outside this scope; coordinate with whoever audits settings.

**Reviewer: what was re-checked**

All cited numbers re-read and correct. config.rs:286-302 clamps font_size 4-72, opacity 0-1, scrollbar_width 0-20, focus_border_width 1-10; it is the only clamp in load_config (config.rs:2320) and import_profile (profiles.rs:183). settings/model.rs:258-274 has the stepper bounds 6-48, 2-20, 0-20, 8-48, 16-60, 1-10. settings/apply.rs:130-133 stores font_size unclamped; apply.rs:178-203 clamp with the same numbers as the steppers. The AgentApiConfig ceiling consts (config.rs:2014-2024, applied at 2121-2157) and apply.rs:343 reusing CLIPBOARD_MAX_WRITE_BYTES_CEILING are as described. lat.md/settings.md:230 states the apply clamp is meant to equal the stepper range. What does not hold is the drift mechanism: git log -S shows the 4-72 clamp dates from f7999713 (2026-03-26) and the 6-48 stepper from 9a249e40 (2026-07-24, the GPUI settings port), and neither has been retuned. The disagreement is original, not accumulated.

**Reviewer: corrections**

(1) There is a fourth layer the auditor missed: MIN_FONT_SIZE = 6.0 is declared twice in the client (zoom.rs:18 and terminal_element.rs:58) and floors the rendered size (terminal_element.rs:124), so the load clamp's 4.0 lower bound is unreachable in practice and the effective floor already equals the stepper's. (2) model.rs has 21 stepper call sites, not 17. (3) 'status_bar_height = 500 straight into chrome layout' is a self-inflicted cosmetic result of hand-editing, with no crash path shown. (4) A settings range narrower than the file-accepted range is a common deliberate pattern; no comment says either way.

**Reviewer: assessment of the proposal**

The full proposal (ScribeConfig::clamped() over every bounded key at load and import) is a behaviour change for existing users: a hand-edited tab_height = 14 or font_size = 60 would be silently altered on the next load after upgrade, and the two disputed ranges need a product decision. That part is not a refactor. The part with real duplicated-decision evidence is the model.rs/apply.rs pair, nine keys whose bounds already agree and are documented as intended to agree. Hoisting those into shared consts (in config.rs beside the defaults, or in the settings module) and building both the stepper tuple and the apply clamp from them is behaviour-preserving, about half a day, and can be pinned with a table test. Folding the two MIN_FONT_SIZE copies into the same const is a natural addition. Leave the load clamp alone unless someone wants the behaviour change.

## common-protocol-4: Local IPC has no build identity, so compatibility shims have no retirement condition and accumulate

- **Lane:** maintainability (dead weight / migration code that never dies (lenses 6, 9))
- **Reviewer verdict:** Partially confirmed; value 2/5; effort M; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 3/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-common/src/protocol.rs:16-22 (REMOTE_PROTOCOL_VERSION doc: 'Never used on the local Unix socket, where client and server always ship together')`
- `crates/scribe-common/src/protocol.rs:212-265 (LegacyLogin, ControllerWire, ParticipantWire: 'can go once no client older than remote protocol 14 can still be running')`
- `crates/scribe-common/src/protocol.rs:1480-1486 (CodexTaskLabelChanged / CodexTaskLabelCleared)`
- `crates/scribe-common/src/protocol.rs:2525-2527 (SessionInfo.codex_task_label 'retained for backward compatibility')`
- `crates/scribe-common/src/protocol.rs:1800-1805 (ScrollBottom 'Legacy bottom-snap frame')`
- `crates/scribe-common/src/protocol.rs:367-385 and 2557-2596 (pi_launch_metadata, make_pi_provider_compatible)`
- `crates/scribe-server/src/ipc_server.rs:15111-15123 (convert_metadata_event rewrites provider-tagged Codex labels back into the legacy variants)`
- `crates/scribe-server/src/ipc_server.rs:11006-11007 (task_label written twice into every SessionInfo)`
- `crates/scribe-client/src/main.rs:20893-20898 and 21619 (client still decodes both spellings)`

**Evidence**

The doc at protocol.rs:21-22 and the doc at 212-218 contradict each other: one says local peers always ship together, the other says a window outlives a server upgrade. Because Hello carries no build or generation number, nobody can tell when an old peer is gone. Shim inventory, exhaustive for this file: (1) CodexTaskLabelChanged/Cleared, superseded by TaskLabelChanged{provider} on 2026-05-02 (9cb68d89) and still the only spelling the server emits for Codex seven months later; (2) SessionInfo.codex_task_label, duplicated on every SessionList (17 `codex_task_label: None` literals in tests); (3) ScrollBottom, whose last server producer was removed 2026-08-16 (2cf219c4) yet still has ~20 references across client main.rs, ipc_bridge.rs and scribe-test daemon.rs; (4) LegacyLogin and its two wire structs; (5) the Pi legacy ShellTool path and two downgrade functions; (6) the background-wait downgrade; (7) 13 Hello and 10 Welcome capability bools, most sent as the constant `true` by the desktop client (main.rs:18065-18081).

**Why it matters**

Each shim is a second spelling that every reader must keep handling: a new consumer of task labels has to match four variants and two SessionInfo fields; a change to prompt/scroll ordering in ipc_bridge.rs has to preserve a PaneOp no server sends. With no way to prove the old peer is extinct, deletion is never safe, so the set only grows (three shims added since mid-August).

**What the auditor ruled out**

Checked lat.md/protocol.md:740-754 ('Protocol Compatibility After Feature Removal'): it notes 'Local Unix-socket IPC has no version negotiation, so a version bump provides no protection' and treats that as a constraint, not a goal. Checked whether the capability bools are runtime-negotiated: scribe-test and the mobile session profile do send different sets, so the bools are partly 'what this client kind implements' and cannot all be replaced by one number; the proposal keeps them. Checked that new-client/old-server is real (ScrollBottom direction): postinst:1084-1085 defers the server restart while the client binary is already replaced.

**Proposed change**

Add `pub const LOCAL_PROTOCOL_GENERATION: u32` beside REMOTE_PROTOCOL_VERSION and carry it as a serde-default `generation: u32` on Hello and Welcome (0 = a build that predates it). Have each side log the peer generation once per connection. Annotate each shim with the generation that made it unnecessary, and define a floor constant `MIN_LOCAL_PEER_GENERATION`; a peer below the floor gets the existing ServerMessage::Error plus close (server side) or a status line asking to restart the server (client side). Shims below the floor become deletable, starting with the two Codex variants, codex_task_label and ScrollBottom once one release has shipped with the field. Fix the contradictory doc at protocol.rs:21-22 in the same change.

**Pinned by**

Existing: protocol.rs tests frames_that_named_an_account_still_decode_in_an_older_window, pi_compatibility_helpers_choose_structured_or_legacy_metadata; server test codex_task_label_metadata_preserves_legacy_wire_variant (ipc_server.rs:18684) must be retired with the shim. Needed: a test that a Hello without `generation` decodes as 0 and is still served.

**Enables / depends on**

Depends on nothing; pairs with common-protocol-1 (tolerant reader shortens the floor's blast radius). Unblocks deleting roughly 60 lines of protocol.rs and the ScrollBottom plumbing in the client.

**Reviewer: what was re-checked**

The inventory is real. CodexTaskLabelChanged/Cleared (protocol.rs:1480-1486) are still the only Codex spelling the server emits (ipc_server.rs:15111-15123, pinned by the test at 18684). codex_task_label is written beside task_label (ipc_server.rs:11007, 15191) and read as a fallback at client main.rs:21619; there are 17 `codex_task_label: None` literals. ScrollBottom has no production server producer (all ipc_server.rs hits are at 17541+ in tests, plus a doc comment at 248) but about 36 references across client, tests and scribe-test. The doc contradiction is real: protocol.rs:21-22 says local peers 'always ship together', while protocol.rs:212-218 and lat.md/protocol.md:764 say a window outlives a server upgrade. Not tracked in specs/017, specs/022 or .beads. Two central claims do not survive, though.

**Reviewer: corrections**

(1) 'Deletion is never safe, so the set only grows' is contradicted by the repo's own record. lat.md/protocol.md:740-750 ('Protocol Compatibility After Feature Removal') documents four variants and six types deleted outright with no shim, and lat.md/protocol.md:762 records RemoteHandshake, RemoteHandshakeReply and RemoteRefusal deleted at protocol 14. (2) ScrollBottom's retention is documented as deliberate (lat.md/protocol.md:383, 'remains a named MessagePack variant for old-server decoding'; client.md:239), so it is a choice lacking a sunset, not an oversight. (3) Inventory item 7 (capability bools) is negotiation, not a shim, as the auditor half-concedes. (4) Not mentioned: handoff.rs:244 and session_manager.rs:282 keep their own codex_task_label in server-to-server handoff state, a separate compatibility surface. (5) Removing remote-visible variants requires a REMOTE_PROTOCOL_VERSION bump under the exact-match rule (protocol.rs:16-22).

**Reviewer: assessment of the proposal**

The generation counter does not deliver what the finding wants. A floor that answers a below-floor peer with Error plus close recreates, for every client that predates the field (generation 0), the exact reconnect loop LegacyLogin was written to avoid, because those clients cannot show a 'restart' message. So the floor can never be raised above the first shipped generation for them, and closing a user's live window on purpose sits badly with the constitution's rule on disruptive runtime action. Logging the peer generation gives observability only on machines whose logs the developer can read. It also adds two more fields to the Hello/Welcome literals in common-protocol-2. A smaller path with most of the payoff: fix the contradictory doc at protocol.rs:21-22; write an explicit sunset rule into lat.md/protocol.md, as the existing removal precedent implicitly did; and retire the Codex variants, codex_task_label and ScrollBottom after common-protocol-1 lands, since a tolerant client reader makes a removed server-to-client variant a skipped frame rather than a dead connection. Switching the server to emit TaskLabelChanged with provider CodexCode is decodable by every client since 9cb68d89 (2026-05-02).

## common-protocol-5: protocol.rs mixes the two message enums with domain logic and a 2,425-line inline test module; the ratchets only pin the enums

- **Lane:** maintainability (god file with topic clusters (lens 2))
- **Reviewer verdict:** Partially confirmed; value 2/5; effort M; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 4/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-common/src/protocol.rs:387-665 (Beads board, detail, write and graph types)`
- `crates/scribe-common/src/protocol.rs:666-823 (CI run types plus retention policy: CiRunState impl, show_ci_head, CI_PASSED_SHOWN_SECS)`
- `crates/scribe-common/src/protocol.rs:2071-2396 (WorkspaceTreeNode, extract/insert/swap/equalize algorithms, PaneTreeNode)`
- `crates/scribe-common/src/protocol.rs:2832-5256 (mod tests)`
- `tools/check-reachability.sh:170-178 and 247-248 (enum_variants regex over a slurp of protocol.rs)`
- `tools/check-parity-inventory.sh:497-508 (same file, both enums)`

**Evidence**

Blame-distinct commits per region of the current file: ClientMessage enum 42, ServerMessage enum 46, tests 41, header types 26, session-info/compat 16, workspace tree 9, Beads 8, update/release 8, CI 6, LAN info 4. So the enums and the tests are the hotspot; the topic clusters are comparatively quiet but make up about 1,000 lines that every reader scrolls past, and the workspace-tree and CI sections are pure algorithms (no serde concern) whose tests sit 3,000 lines away at 5005-5256. The file took 62 commits since July and is one of the three files the rubric lists as still growing. The clone report's protocol.rs entries (2949-3407, 5057-5138) are all inside the test module.

**Why it matters**

Every protocol change and every unrelated Beads, CI or tree-algorithm change lands in the same file and the same test module, so concurrent branches conflict there, and a reviewer of a wire change cannot see at a glance whether logic changed. The ratchets look like they forbid a split, which discourages it, but they only require that `pub enum ClientMessage {` and `pub enum ServerMessage {` with 4-space-indented variants stay in crates/scribe-common/src/protocol.rs.

**What the auditor ruled out**

Read both ratchet scripts: they slurp protocol.rs and regex-match only the two enum bodies, so nothing else is pinned to the file. Checked lat.md: 71 symbol links of the form [[crates/scribe-common/src/protocol.rs#Symbol]] exist (SessionPromptState 6, MAX_CI_TRACKED_HEADS 5, show_ci_head 2, WorkspaceTreeNode 2, ...); those naming moved items need their path updated and `lat check` rerun. The repo already uses the foo.rs + foo/ child layout (scribe-client/src/lan.rs + lan/tests.rs, scribe-server ipc_server/tests/*.rs). Rejected a split of the enums themselves: that would break both ratchets and the frozen local wire for no gain.

**Proposed change**

Keep protocol.rs as a file (not protocol/mod.rs) containing both enums, Hello/Welcome payloads and the small shared types. Add private child modules with `pub use` re-exports so every `scribe_common::protocol::X` path keeps working: protocol/beads.rs (387-665), protocol/ci.rs (666-823 with its two tests), protocol/workspace_tree.rs (2062-2396 with the tree tests from 5005-5177), protocol/remote.rs (2738-2830 LAN and trust info types), and protocol/tests/{capabilities,beads,ci,transfer,releases}.rs for the rest of the test module. Do it as pure moves, one module per commit, updating the affected lat.md links each time. The ratchets need no change.

**Pinned by**

The existing protocol.rs test module moves with the code; `just reachability`, `just parity-inventory` and `lat check` confirm the ratchets and doc links still resolve.

**Enables / depends on**

Easier after common-protocol-2 (fewer giant literals to move). Should not be done concurrently with other protocol.rs work because it is all moves.

**Reviewer: what was re-checked**

The structural facts hold. An outline of protocol.rs shows the Beads types at 391-665, CI types and retention policy at 669-823, the workspace-tree enum plus private algorithms (extract/insert/swap/equalize) at 2065-2396, LAN/trust info at 2743-2830, and `mod tests` from 2832 to 5256 (2,425 lines). Both ratchets slurp protocol.rs and regex only the two enum bodies (check-reachability.sh:170-178, 247-248; check-parity-inventory.sh:497-508); a grep of tools/, justfile, pre-commit and CI config finds no other reference to the file. lat.md has 71 `[[crates/scribe-common/src/protocol.rs#...]]` links over 45 distinct symbols. The file has 62 commits since July. What is weak is the mechanism: by the auditor's own blame numbers the clusters to be moved are the quiet ones (Beads 8, CI 6, tree 9) while the conflict-prone parts (the two enums, 42 and 46, and the tests, 41) stay in place. I did not re-derive the per-region blame counts.

**Reviewer: corrections**

Minor range offsets: Beads starts at 391 (BEADS_BOARD_PROTOCOL_VERSION), CI at 669, the tree section at 2065 (LayoutDirection), LAN info at 2743. Besides the 71 lat.md links there are 31 `@lat:` annotations inside protocol.rs itself that travel with moved code and need `lat check` after each move.

**Reviewer: assessment of the proposal**

It would work. The private tree helpers are used only by the WorkspaceTreeNode impl and its tests, so they move as a unit, and re-exports keep every `scribe_common::protocol::X` path. Constraints: pedantic clippy is denied workspace-wide (Cargo.toml:187), so child modules need explicit imports rather than `use super::*`, and the re-exports should be explicit lists. The lat.md links to moved symbols must be rewritten in the same commit, and `lat check`, `just reachability` and `just parity-inventory` rerun; these are static gates outside cargo test, but no GUI or server is needed. Realistic payoff is navigability and co-locating the tree/CI algorithms with their tests. Conflict reduction comes almost entirely from splitting the 2,425-line test module into topic files, so do that half first. It is close to the 'file is long' anti-finding and is rescued only by the cluster evidence; schedule it after common-protocol-2, not on its own.

## common-protocol-6: Config defaults are stated twice per field (serde attribute fn and hand-written Default impl) across 29 structs

- **Lane:** maintainability (duplicated source of truth (lenses 1, 7))
- **Reviewer verdict:** Partially confirmed; value 2/5; effort M; regression risk medium
- **Auditor scores:** Interest 2/5, Exposure 3/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- crates/scribe-common/src/config.rs:123-225 (AppearanceConfig: 15 per-field default fns plus a 24-line Default impl; the four `default_true` fields are repeated as literal `true`)
- `crates/scribe-common/src/config.rs:1246-1440 (KeybindingsConfig: 56 fields x serde attribute + 56-line Default impl)`
- `crates/scribe-common/src/config.rs:1453-1676 (56 default_* keybinding fns)`
- `crates/scribe-common/src/config.rs:2170-2218 (RemoteConfig: already uses struct-level #[serde(default)])`

**Evidence**

Scripted count over the non-test part of config.rs: 31 structs, 29 with a manual `impl Default`, 166 fields in those, of which 103 also carry `#[serde(default = "fn")]`. 18 of those 103 express the same default as a literal in one place and through a fn in the other (for example AppearanceConfig.retained_gpu_bases: `default_true` at line 156, literal `true` at line 208). I compared all 103 pairs and found no value mismatch today. Two structs (RemoteConfig, LanRemoteConfig) already use struct-level `#[serde(default)]`, which makes the Default impl the single source. config.rs has 25 commits and 7 fix commits since July.

**Why it matters**

Adding a config key takes four edits in this file (field, serde attribute, default fn, Default impl line). If the two defaults ever differ, the effective default depends on whether the user's file contains the enclosing table header: a missing table uses the Default impl, a present table with the key missing uses the serde fn. Nothing tests that they agree except for agent_api.

**What the auditor ruled out**

Checked for a reason per-field fns are needed: structs with custom Deserialize (ClipboardPolicyConfig, AgentApiConfig) go through *Raw structs and are unaffected; KeyComboList has a custom visitor but that is per value, not per struct. Struct-level `#[serde(default)]` fills missing fields from `Default::default()`, which is the semantics the Default impls already encode. Checked for an existing agreement test: only agent_api_config_defaults_deny_and_absent_table_matches (config.rs:2609).

**Proposed change**

Put `#[serde(default)]` on each config struct that has a manual Default impl, delete the per-field `#[serde(default = ...)]` attributes and the default_* fns that are then unused (inline their values into the Default impl; keep fns that are shared or pub). Do KeybindingsConfig first, since it removes 56 attributes and lets the 56 fns collapse into the Default body. Before the change, add one characterization test that for every table name asserts `toml::from_str::<ScribeConfig>("[table]\n")` serializes identically to `ScribeConfig::default()`.

**Pinned by**

New table-header characterization test described above; existing config.rs tests (ai_context_thresholds_deserialize_partial, prompt_bar_font_size_defaults_to_following_the_terminal, focus_follows_mouse_defaults_off_and_persists_true) and crates/scribe-client/src/config/tests.rs.

**Enables / depends on**

Natural to do in the same pass as common-protocol-3, which adds the range consts next to the defaults.

**Reviewer: what was re-checked**

The basic shape is real: config structs carry per-field `#[serde(default = "fn")]` and a hand-written Default impl. My scripted pass over the non-test part of config.rs agrees on 166 fields in manual-Default structs and finds 110 fn attributes (the auditor says 103), 51 bare field-level `#[serde(default)]` and 5 with none (ClipboardPolicyConfig, custom Deserialize). I did not re-compare all value pairs. Three supporting claims are wrong or overstated, and they change the cost-benefit.

**Reviewer: corrections**

(1) False precedent: no struct in config.rs has container-level `#[serde(default)]`. RemoteConfig (config.rs:2169-2206) and LanRemoteConfig (2262-2275) derive Serialize/Deserialize with field-level attributes (`#[serde(default)] enabled`, `#[serde(default = "default_remote_port")] port`) exactly like the others; their doc comments refer to the field attribute on the parent struct. (2) 'Stated twice' is mostly 'referenced twice': the Default impls call the same fn the attribute names (config.rs:196-225 has `font_size: default_font_size()`, `opacity: default_opacity()`; KeybindingsConfig::default at 1397-1415 calls default_new_tab() and the rest). The value has a single source in all but the default_true cases (19 attributes use default_true against a literal `true`). (3) About 27 keybinding default fns have a third consumer, migrate_legacy_macos_keybindings (config.rs:1700-1750, called under #[cfg(target_os = "macos")] at 2322), so they cannot be collapsed into the Default body. (4) My regex finds 24 manual Default impls over 32 pub structs versus the auditor's 29 of 31; the gap is probably enum impls and I did not resolve it.

**Reviewer: assessment of the proposal**

Container-level default is semantically sound where a struct has a Default impl, but the proposal as written has traps. The 51 bare field-level defaults take precedence over a container default and must be kept or individually proven equal to the Default impl value. config.rs:647 uses `#[serde(default, flatten)]`, which goes through a different deserialize path. Deleting default fns that look unused on a Linux build would break the macOS-only migration, which only macOS CI catches. Net saving is the attribute lines plus the roughly 30 fns with no other consumer; adding a key drops from four edits to two or three. The real exposure (the two defaults diverging) is confined to the default_true/literal pairs and can be closed with zero production change by the characterization test the auditor already proposes: every `[table]` with no keys must deserialize equal to ScribeConfig::default(). Do that test alone first (S effort); it gets most of the stability value. The attribute cleanup is then optional tidying of a 25-commit file.

## Examined and found sound

- Variant liveness (all 62 ClientMessage and all 79 ServerMessage variants grepped for producers and consumers by crate): every ClientMessage variant has a production sender and a production handler; none is test-only. ClientMessage::LanHello has no server match arm because the server decodes it through scribe_remote_core::bootstrap::Preamble::LanHello, and the two shapes are pinned together by session_observer.rs::session_offer_still_refuses_on_a_legacy_server.
- ServerMessage: every variant has a production consumer; the only one with no production producer is ScrollBottom (covered in common-protocol-4). The seven variants the GPUI reader does not handle (tools/reachability-baseline.txt) are replies consumed by scribe-cli or the settings one-shot connection, so they are not dead.
- Clone report 'session_lifecycle.rs:464 == screen_replay.rs:480 (26 lines) [PP]' is mislabelled: both sides are test fixtures (blank_cell, snapshot_with_text) inside #[cfg(test)] mod tests. No production duplication; not worth a shared fixture crate.
- Clone report entries inside protocol.rs (2949-3407, 5057-5138) are all in the inline test module (per-capability old/new Hello and Welcome literals); addressed by common-protocol-2 rather than as duplication.
- Wire encoding: every production encode site uses rmp_serde::to_vec_named (framing.rs:60, remote-core framing, handoff.rs:493, state_dump.rs:130, env envelope); no positional msgpack crosses a version boundary. handoff.rs:71-72 documents the v6 switch from positional to named.
- framing.rs BinarySessionReplay (#[serde(remote)] mirror of SessionReplay, lines 127-140) could silently drop a new field, but the round-trip assertion in write_server_message_gates_binary_pty_output_and_session_replay would fail on it.
- ids.rs: SessionId, WorkspaceId, WindowId are UUID newtypes from one macro; PromptId is a newtype. Correlation ids (transfer_id, move_id, request_id, correlation_id, participant_id) are raw u64 but each is scoped to one request/reply pair; no mix-up bug found in history, so newtypes would be speculative. launch_id as a bare String is a documented decision (ids.rs:62-70).
- client main.rs server_message_variant (79-arm name table) looks like derivable boilerplate but is deliberately exhaustive: it is the compile-time half of the reachability gate (doc at main.rs:19511-19517).
- KeybindingsConfig action names are listed in five client tables (keybindings.rs Bindings, parse, settings apply.rs setters, model.rs list, window.rs section classifier). I cross-checked all 56 names across four of them by script: no drift, and only two actions were added since July, so exposure is low. The common-side cost is covered by common-protocol-6.
- Config read-modify-write paths (settings/apply.rs:22-27, clipboard.rs:248-262, main.rs:21343-21355) all abort on a load error instead of saving defaults over a broken file; save_config uses write_atomic (temp file, fsync, rename).
- ScribeError: a stringly catch-all (8 of 14 variants are {reason: String}; only Io, Deserialization and SessionLimitReached are ever matched). error.rs has near-zero churn, so a redesign is not justified; the one part that matters (recoverable versus fatal read errors) is folded into common-protocol-1. SessionNotFound and WorkspaceNotFound are never constructed and can simply be deleted.
- ai_state.rs: provider facts (id, display name, binary, resume args) are centralised in one impl with AiProvider::all(); the System sentinel is documented. Sound.
- config_snapshot cache (config.rs:2385-2423): handles poison with into_inner, does not cache load failures, and keeps the first writer's snapshot under a race. Sound.
- Cancel-safety of read_message inside select!: on both client (main.rs:18122-18126) and server (ipc_server.rs:6353-6359) every competing branch ends the connection, so a dropped partial read cannot desynchronise a live stream.
- socket.rs / app.rs path derivation is identity-parameterised and platform-gated in one place; no duplicated path strings found in this crate.

## Not covered

Not examined in depth: kitty_decode.rs (760 lines), perf_probe.rs (606), macos_launchd.rs (725; macOS-only, Result<_, String> throughout, outline only), theme.rs and theme_community_presets.rs (generated data excluded), screen.rs, profiles.rs, hook.rs, agent.rs bodies (outlines and the parts referenced from protocol.rs only). screen_replay.rs: read the cloned region, constants and outline, not the full SGR encoder. Server-side classification of which ClientMessage variants are local-only, transient or need an established window (ipc_server.rs:5113-5150 and neighbours) is enforced by parallel match lists while protocol.rs states it only in doc comments; I saw it but did not audit it, as it belongs to the ipc_server scope. The settings-UI half of the config findings (crates/scribe-client/src/settings) was read only where cited. The mobile app's use of scribe-remote-core types was not checked. I did not run any build or test, so the wire-identity claim in common-protocol-2 rests on reading serde's internally tagged newtype behaviour and the two existing newtype variants, not on an executed byte comparison. The Beads issue database is not in the checkout (only .beads/interactions.jsonl), so 'not already tracked' means no match in that file.
