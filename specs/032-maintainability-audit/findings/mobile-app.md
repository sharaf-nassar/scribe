# Audit findings: mobile-app

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

apps/mobile is a Flutter app over a Rust bridge, in its own Cargo workspace (not a member of the root workspace).

Rust side (apps/mobile/rust/src):
- api/simple.rs (1,541 lines, 11 commits) is the only FRB boundary. It holds `Dial` and `RemoteSession` (opaque; `Mutex<Observer>` plus four dedupe caches: previous_frame, pixels, previous_windows, previews; a `watch` cancel flag), about 25 hand-mirrored view structs and enums, the `ClientError`-to-`Failure` mapping, and colour resolution.
- demo.rs and demo/ are a second, in-process host that answers the session protocol over a duplex pipe.
- frb_generated.rs is committed codegen output.

Dart side (lib/, about 7.3k hand-written lines):
- connection.dart (1,112 lines, 10 commits) defines `Connection extends ChangeNotifier`, the single owner of saved hosts, dial, session list, frame poll, control, input queue, project/board watch, discovery and reconnect backoff. It has about 45 mutable fields, 14 of them bools, and four timer loops.
- main.dart derives the navigator stack from Connection state; screens listen and never call the bridge.
- storage.dart holds versioned JSON state behind a pigeon `DeviceApi` (Android Keystore/AtomicFile, iOS Keychain).
- cells.dart holds wire constants pinned to Rust source by tests.

Seam: crates/scribe-remote-core (a workspace member) owns the wire types, framing, the `Observer` client (10 s per-exchange timeout, stream owned by the exchange for cancel safety), keyboard and image geometry.

CI: mobile.yml runs flutter analyze, the pigeon regeneration diff, cargo test, flutter test and a dev APK build. Tests against a real host run only by hand through run-device-test.py.

## mobile-retry-timer-1: One Timer field serves both the 50 ms frame poll and the reconnect backoff, so scrolling the stale screen cancels auto-reconnect

- **Lane:** stability (Concurrency & lifecycle: shared timer handle / invariant by convention)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 2/5, Likelihood 3/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `apps/mobile/lib/connection.dart:144 (_timer)`
- `apps/mobile/lib/connection.dart:605 (_poll re-arms _timer)`
- `apps/mobile/lib/connection.dart:928-931 (_pollNow cancels _timer unconditionally)`
- `apps/mobile/lib/connection.dart:935-941 (scrollTo -> _pollNow)`
- `apps/mobile/lib/connection.dart:943-958 (_retry stores the backoff in _timer and sets _retrying)`
- `apps/mobile/lib/terminal_screen.dart:464 (onHistory: _link.scrollTo wired whether online or not)`
- `apps/mobile/lib/terminal_screen.dart:474-477 (offline overlay is IgnorePointer, so drags still reach the viewport)`
- `apps/mobile/lib/terminal_screen.dart:229 (title 'Reconnecting' while _link.retrying)`
- `apps/mobile/lib/terminal_view.dart:248-254 (_scrollBy -> onHistory)`

**Evidence**

`_retry` does `_set(() => _retrying = true); _timer = Timer(delay, () { _retrying = false; ... connect(host!, resume: true) })`. `_pollNow` does `_timer?.cancel(); unawaited(_poll(_generation));`, and `_poll` returns at once when `_remote == null`. `scrollTo` calls `_pollNow` whenever the history offset changes and has no online check. After a link drop the last frame is deliberately kept on screen: `_cancelConnection` does not drop it, and the dimming overlay ignores pointers. A drag into scrollback during the 0.5-8 s backoff therefore cancels the pending redial. `_retrying` is never cleared: the control bar reads 'Reconnecting' indefinitely and the windows screen keeps its dialing state, but no dial is scheduled. No test anywhere in apps/mobile mentions retry or backoff: a grep over test/ and integration_test/ for retry, _timer and backoff matches only a demo issue title.

**Why it matters**

Trigger path: the link drops while a session is open, so `_poll` catches the Failure and calls `_cancelConnection()` then `_retry()`. The user scrolls the frozen screen, which runs `_scrollBy` -> `onHistory` -> `Connection.scrollTo` -> `_pollNow` -> `_timer.cancel()`. Automatic reconnect silently stops and the UI claims it is still reconnecting. Recovery needs a manual tap on Reconnect or backgrounding the app. Reading scrollback is exactly what someone does while waiting for a reconnect.

**What the auditor ruled out**

I checked every `_timer` use (lines 191, 605, 717, 929, 952, 974). `_operate` returns before its cancel when `_remote == null`. `backToSessions` cancels and then redials itself. `enqueue` and `wheel` are gated on `canType` and cannot reach `_pollNow` offline. Only `scrollTo` reaches the cancel while a retry is pending. lat.md/client.md (Mobile Session Client) and specs/031 spec.md:365 both state the intent that transient failures retry with bounded backoff while foregrounded; nothing documents a scroll cancelling it. The Reconnect button stays enabled (busy is false), so this is degraded behaviour and not a dead end. I did not run it on a device.

**Proposed change**

Add `Timer? _retryTimer` to Connection. `_retry` assigns it; `_cancelConnection` and `dispose` cancel it and clear `_retrying`. `_timer` becomes poll-only. Make `_pollNow` a no-op when `_remote == null`. Four lines touched.

**Pinned by**

No existing test. Needs a characterization test using the injectable dial from mobile-connection-owner-2: under fakeAsync, fail the link, call `scrollTo(3)` during the backoff, advance time, and expect a second dial and `retrying == false`.

**Enables / depends on**

Best landed together with the dial seam in mobile-connection-owner-2 so the fix is pinned.

**Reviewer: what was re-checked**

Re-read apps/mobile/lib/connection.dart end to end. `_retry` (943-958) stores the backoff in `_timer` and sets `_retrying = true`; `_pollNow` (928-931) cancels `_timer` unconditionally; `scrollTo` (935-941) calls `_pollNow` with no online check; `_poll` (538-546) returns at once when `_remote == null`, so nothing re-arms. `_cancelConnection` (181-204) keeps the last frame (only `_dropFrame` clears it), so `frame.availableHistory` still allows a non-zero clamp. apps/mobile/lib/terminal_screen.dart:464 wires `onHistory: _link.scrollTo` unconditionally and 474-477 is an IgnorePointer overlay; apps/mobile/lib/terminal_view.dart:248-254 calls onHistory whenever `_history` changes. I checked every other `_timer` site: `_operate` (716-717) returns before its cancel when `_remote == null`; `backToSessions` (974, 992-994) cancels but redials itself; `enqueue`/`wheel` are gated on `canType`, which needs `online`. `_retrying` is cleared only in the timer callback (953) and `_cancelConnection` (194), so after the cancel the terminal bar (terminal_screen.dart:229) and windows screen (windows_screen.dart:248) show a reconnect that is not scheduled until a manual Reconnect, a back gesture or a background/foreground cycle. No test covers it: grep of test/ and integration_test/ for retry/backoff/_timer finds only a demo issue title and the hand-run reconnect soak. lat.md/client.md:3980-3981 and specs/031-mobile-session-client/spec.md:365 state the intent (bounded backoff while foregrounded); nothing documents scroll cancelling it. No mobile entry in specs/017, specs/022, docs/solutions or .beads/interactions.jsonl. Not run on a device (read-only audit).

**Reviewer: corrections**

All cited line numbers are accurate. Two precision points: (1) the exposure window is only the backoff sleeps (0.5+1+2+4+8 = 15.5 s at most across five tries), not the dial itself; a scroll during a dial cancels an already-fired timer and is harmless. (2) The trigger needs the history offset to change, so a drag inside the local rows of a zoomed view, or on a frame with availableHistory 0 (alt screen), does not trip it. '_retrying is never cleared' should read 'not cleared until the next _cancelConnection' (manual Reconnect, back, or backgrounding).

**Reviewer: assessment of the proposal**

Works, and no hidden coupling found. The one-line minimum is `if (_remote == null) return;` at the top of `_pollNow`, which closes the only reachable path. The separate `_retryTimer` is still worth the extra three lines because it removes the shared-handle hazard for future callers; it must be cancelled in `_cancelConnection` (connect() relies on that to stop a pending retry when the user taps Reconnect) and `_retrying` must stay cleared there. A pin does not strictly need the dial seam: a real refused loopback dial with resume:true plus `frameView.value = <frame with history>` reaches the path, but it is real-time and brittle; the fake-dial test is better.

## mobile-error-mapping-3: ClientError is classified for the phone by a wildcard and developer Display strings; the errno fix covered one variant, and a session ending tears down the whole link

- **Lane:** stability (Error design: stringly errors crossing the bridge, wildcard classification)
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Severity 2/5, Likelihood 4/5, confidence 4/5; effort M; risk low; behaviour-preserving: no

**Locations**

- apps/mobile/rust/src/api/simple.rs:171-192 (impl From<ClientError> for Failure; `_ => FailureCode::Connection`; message = error.to_string())
- `apps/mobile/rust/src/api/simple.rs:196-208 (io_words)`
- `apps/mobile/rust/src/api/simple.rs:1230-1248 (display_control: second Refusal-to-sentence table with its own wildcard)`
- `apps/mobile/rust/src/api/simple.rs:1442-1453 (test covers ClientError::Io only)`
- crates/scribe-remote-core/src/client.rs:37-64 (ClientError; `#[error("session operation refused: {0:?}")] Refused(Refusal)`)
- `crates/scribe-remote-core/src/client.rs:512-557 (exchange maps stream failures to ClientError::Wire)`
- `crates/scribe-remote-core/src/framing.rs:9-19 (WireError::Io displays as "connection I/O failed: {0}")`
- `apps/mobile/lib/connection.dart:609-616 (_poll: any Failure -> _cancelConnection + error = failure.message)`
- `apps/mobile/lib/connection.dart:526-534 (open: same)`
- `crates/scribe-server/src/ipc_server/session_access.rs:437-461 and :647-656 (Read on an ended session answers Refusal::SessionNotFound)`

**Evidence**

Three defects share one cause.

1. The errno leak is only half fixed. Commit 0e711ab9 ("A failed socket is worded for a person instead of ending in an error number") added `io_words`, but applies it only to `ClientError::Io`. That variant is produced only by the TCP connect and DNS lookup. Every failure on an established link goes through `Observer::exchange`, which returns `ClientError::Wire(WireError::Io(e))`. Its message is the raw chain "connection I/O failed: Connection reset by peer (os error 104)", and `_poll` shows it as `error`. The `ConnectionReset | BrokenPipe | UnexpectedEof => "The connection to that computer was lost."` arm is therefore nearly unreachable for the case it describes.

2. Refusals reach the user as a Debug-formatted enum: "session operation refused: SessionNotFound", or InputBusy, ResourceLimit, NotReady.

3. Dart reads only 2 of the 16 FailureCode variants (verifyHost, inputUncertain) plus `linkLost`. A per-session refusal in `_poll` or `open` therefore runs `_cancelConnection()`. When the viewed shell exits, the server answers SessionNotFound; the phone closes the whole host link, shows 'Disconnected' with the Debug string, and does not retry because Refused is not link_lost. Only a manual Reconnect reaches connection.dart:339, 'That session has ended. Choose another one.'

Separately, Wire::Decode, Frame, Protocol and Tls errors all fall into the wildcard as `Connection`. They are auto-retried five times and mark input as 'uncertain'.

**Why it matters**

User-facing wording is decided in three places: thiserror attributes in remote-core, `io_words` and `display_control` in simple.rs, and status strings in connection.dart. The classifier has a wildcard, so a new ClientError, WireError or Refusal variant compiles silently into 'Connection, retry' with developer text. The last fix patched one variant because nothing forces a decision per variant. The trigger paths are routine: any drop of an established link (server restart, RST, network change) and any session exit while viewed.

**What the auditor ruled out**

I traced every producer of `ClientError::Io`: client.rs `connect()` and `lookup_host` in simple.rs:562-568, both via `?`. `framing::write` and `framing::read` return WireError. I confirmed `capture_frame` returns SessionNotFound and that `read()` relays it as Response::Refused. I grepped lib/ for `FailureCode.` and `failure.code`: 9 hits, all in connection.dart, and only verifyHost and inputUncertain are compared; the rest feed `_retry` or `linkLost`. A hard Wi-Fi loss with no RST surfaces as `ClientError::Timeout` ("connection timed out"), which is fine. lat.md/client.md says 'A computer's refusal is shown as a sentence (refusal_words)', but that function covers only the four auth words. There is no mobile entry in specs/017 or docs/solutions.

**Proposed change**

In simple.rs, replace the `From` impl body with an exhaustive `fn classify(error: &ClientError) -> (FailureCode, Cow<'static, str>)` with no `_` arm over ClientError and a nested match on WireError:
- `Wire(WireError::Io(e))` and `Io(e)` both use `io_words(e.kind())`.
- `Wire(Limit | Decode | Encode)`, `Frame` and `Protocol` share one plain sentence.
- `Refused(r)` uses a single `fn refusal_sentence(Refusal) -> &'static str` that `display_control` also calls, removing the second table.

Add `FailureCode::SessionEnded` for SessionNotFound and StaleAttachment. In connection.dart `_poll` and `open`, handle it by returning to the session list on the same link with the existing 'That session has ended' message, not by `_cancelConnection()`. Regenerate the bridge.

**Pinned by**

Extend `a_failed_socket_reaches_the_phone_without_an_error_number` (simple.rs:1442) with `ClientError::Wire(WireError::Io(raw))`. Add a test that walks every Refusal and asserts the message does not contain "refused:" or the variant identifier. Add a Dart test with a fake RemoteSession (see mobile-connection-owner-2) whose `frame()` throws SessionEnded and expects `online` to stay true and `selected == null`.

**Enables / depends on**

Needs an FRB regeneration for the new code. The Dart half is easiest to pin after the dial seam in mobile-connection-owner-2.

**Reviewer: what was re-checked**

Re-read apps/mobile/rust/src/api/simple.rs:171-208: the code match ends `_ => (FailureCode::Connection, None)` and the message match applies `io_words` to `ClientError::Io` only, otherwise `error.to_string()`. crates/scribe-remote-core/src/client.rs:512-531 (`exchange`) returns `ClientError::Wire(error)` for every failure on an established link, and crates/scribe-remote-core/src/framing.rs:11-12 renders it as "connection I/O failed: {io}", so the errno text reaches `error = failure.message` at connection.dart:613. `ClientError::Io` is produced only by the TCP connect/set_nodelay (client.rs:561-565) and the DNS lookup (simple.rs:562-568), so the 'connection was lost' arm of `io_words` is close to unreachable for its stated case. `Refused` displays with `{0:?}` (client.rs:56-57). Session end: crates/scribe-server/src/ipc_server/session_access.rs:647-700 returns `Refusal::SessionNotFound` from `capture_frame` (missing session, finalized gate, cancelled gate) and `read` (437-461) relays it as Refused. On the phone that is FailureCode::Refused, so `_poll` (connection.dart:609-616) runs `_cancelConnection()`, shows 'Disconnected' with the Debug string, and `_retry` declines because `link_lost` (simple.rs:59-61) covers only Connection/Timeout/Closed. `_refresh` (435-449) keeps `selected` when the row is gone (`orElse: () => current`), so nothing else handles the exit. Only a manual Reconnect reaches connection.dart:339. This contradicts documented intent rather than being covered by it: specs/031-mobile-session-client/spec.md:61 requires 'Clear refusal, stale-screen, session-ended, permission and resource-limit states', and lat.md/client.md:3866-3867 says a session that ends takes its screens with it. Dart reads only verifyHost and inputUncertain plus linkLost (grep of lib/). Not tracked in specs/017, specs/022, docs/solutions or .beads.

**Reviewer: corrections**

(1) Commit 0e711ab9's subject is 'fix: make the phone app readable at every text size and on an iPad'; the quoted sentence is from its body. (2) The FailureCode/failure.code grep gives 8 hits in connection.dart (348, 373, 423, 533, 616, 800, 801, 805), not 9; the ninth is a PlatformException code in device.dart:33. (3) The errno leak is wider than stated: connect-time failures after the TCP connect also miss `io_words` - a TLS handshake reset is `ClientError::Tls(LanTlsError::Handshake(io))` ('LAN TLS handshake failed: ... (os error N)', crates/scribe-remote-core/src/tls.rs:137-138), and the preamble/approval/welcome reads are WireError::Io (client.rs:161-164, 179-181). (4) The teardown is not specific to session end: ResourceLimit, ImagesUnavailable and InternalError from the same `capture_frame` take the identical `_poll` path, which also misses the spec's 'resource-limit state'. (5) Classing Protocol/Frame/Wire as Connection is not itself wrong: `Observer` has already called `disconnect()` on those paths, so the link really is gone; only the wording and the five automatic retries are questionable.

**Reviewer: assessment of the proposal**

Sound, with three couplings to respect. (a) Keep every variant whose producer already dropped the stream (Wire, Frame, Protocol, Tls, Timeout, Closed) inside `link_lost`: `RemoteSession::input` (simple.rs:801-815) relies on it to turn a mid-send drop into InputUncertain, and `_operationFailed` (connection.dart:799-803) only tears down on linkLost/inputUncertain. (b) `Response::Shutdown { reason }` also arrives as `ClientError::Refused(reason)` but with the link closed (client.rs:533-536), so Dart cannot treat every Refused as link-alive; a distinct SessionEnded code for the in-band case is justified, and Shutdown-carried reasons need their own handling or they will leave a dead `_remote`. (c) Returning to the list on the same link is feasible: the server accepts Detach for an attachment whose session ended (session_access.rs:413-422) and List needs no attachment. An exhaustive match over ClientError/WireError/Refusal compiles because none is #[non_exhaustive] and it makes remote-core additions a compile error in the mobile crate, which is the point. Needs an FRB regeneration and Dart changes, and the demo host has no ending session, so the Dart half is unpinned without the fake-remote seam. The Rust wording half (io_words for Wire::Io and Tls::Handshake, one refusal sentence table shared with display_control) is a separable S change with most of the user-visible payoff.

## mobile-connection-owner-2: Connection is a 1,112-line state machine kept by convention, with no seam for failure tests; reconnect and backoff have zero CI coverage

- **Lane:** maintainability (God type that is a hotspot / invariants in conventions / test seam)
- **Reviewer verdict:** Partially confirmed; value 3/5; effort L; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 4/5; effort L; risk medium; behaviour-preserving: yes

**Locations**

- `apps/mobile/lib/connection.dart:29-157 (class Connection: fields)`
- `apps/mobile/lib/connection.dart:93-97 (online => _remote != null || staged; @visibleForTesting staged)`
- `apps/mobile/lib/connection.dart:181-204 (_cancelConnection)`
- apps/mobile/lib/connection.dart:256-395 (connect; `Dial()` constructed inline at :293)
- `apps/mobile/lib/connection.dart:272-276 and :1017-1021 (same five-collection reset written twice)`
- `apps/mobile/lib/connection.dart:187-189, :587-589, :977-979 (strokes/mods/locked reset written three times)`
- `apps/mobile/lib/connection.dart:406-466 (_watchSessions/_refresh: identity discipline)`
- `apps/mobile/lib/connection.dart:538-620 (_poll: generation discipline)`
- `apps/mobile/lib/connection.dart:628-700 (_watchProject/_boardDue: current() closure discipline)`
- `apps/mobile/lib/connection.dart:814-926 (input queue cluster)`
- `apps/mobile/lib/connection.dart:1027-1099 (discovery and saved-host cluster)`
- `apps/mobile/lib/src/rust/api/simple.dart:36-49 (Dial and RemoteSession are abstract classes, so they can be faked)`
- `apps/mobile/test/screens_test.dart:45-68 (tests stage state by writing public fields and setting staged = true)`

**Evidence**

Churn: 10 of the 23 commits that touch apps/mobile edit this file, and it gains a block per feature (ea46c30a added 129 lines for project/board).

State: about 45 mutable fields, 14 of them bools (busy, _sendingInput, _draining, _polling, _forceFrame, _retrying, _foreground, _disposed, _watching, _watchAgain, _boardOpen, staged, searching, storageReady). The link state (idle, dialing, verifying, online, retrying, backgrounded) is not a value; it is the combination of `_remote`, `busy`, `_retrying`, `host` and a free-text `status`.

Staleness of an async continuation is checked three different ways: `generation != _generation` (21 sites), `identical(remote, _remote)` (11) and a local `current()` closure (5), alongside 25 `_disposed` and 15 `_foreground` mentions.

Per-scope resets are spread over `_cancelConnection`, the non-resume branch of `connect`, `leaveHost`, `backToSessions`, `_forgetProject` and `_dropFrame`, each clearing an overlapping subset by hand.

Four clusters use disjoint fields:
- input queue: _strokes, _draining, _drained, _mods, _locked, _sendingInput (lines 814-926)
- project/board watch: project, lanes, _boardOpen, _projectTimer, _projectWorkspace, _lanesRevision, _boardAsked
- layout and previews: windows, shownWorkspaces, shownTabs, previews, _wanted, _watching, _watchAgain, _listTimer
- host directory: saved, found, searching, storageReady with load/discover/forget/rename/parseHost, which never touch the live link

Test seam: `Dial()` is constructed inline, so the only ways to test are the in-app demo host, which never fails, or `staged = true`, which bypasses the machine entirely. mobile.yml runs only `flutter test test`. The reconnect soak and viewer tests run by hand through run-device-test.py.

**Why it matters**

Every new per-host or per-session piece of state must be added to the right subset of five reset routines and must pick one of three staleness idioms; nothing checks the choice. The retry-timer defect in mobile-retry-timer-1 is this pattern: one handle reused across two lifecycles, on a path no test can reach. Failure handling (the `on Failure` blocks at :345, :416, :526, :609, :737, :919) cannot be characterized before a refactor, which makes the file risky to change. Every `_set` also notifies all six listeners (five ListenableBuilders plus `_follow`), which already forced two ad-hoc ValueNotifier carve-outs: frameView and previewsChanged.

**What the auditor ruled out**

lat.md/client.md calls connection.dart 'the one owner of the live link' and says 'screens listen to it and never call the bridge'. That single-owner intent is sound and should be kept; the proposal changes internal structure only. I checked that the generation bump in `_operate` and `backToSessions` is deliberate ('Ignore an older viewport completing after this control operation'), so two levels of epoch are genuinely needed: link and view. I confirmed simple.dart declares `abstract class Dial` and `abstract class RemoteSession`, so fakes need no codegen change. `staged` is read only in connection.dart; tests set it. The Beads ledger has no greppable issue file in the checkout, so I could not check whether this is tracked.

**Proposed change**

Step 1 (S, behaviour-preserving): `Connection({Dial Function() dial = Dial.new})`, replacing `Dial()` at :293. Add `FakeDial implements Dial` and `FakeRemote implements RemoteSession` to test/support.dart that can throw `Failure` on demand. Add test/connection_link_test.dart under fakeAsync covering the backoff schedule (500 ms << n, five tries), lost control clearing the queue, and a drop during `_operate` setting deliveryWarning.

Step 2 (M): move owned state into private classes under lib/connection/, each with one `reset()`:
- `_InputQueue`: strokes, modifiers, drain
- `_ProjectWatch`: project, lanes, board timer
- `_LayoutWatch`: windows, shown*, previews, wanted
- `HostDirectory`: its own ChangeNotifier for saved, found and discovery, listened to by hosts_screen

Connection keeps the public getters and delegates. `_cancelConnection`, `leaveHost` and `backToSessions` become calls to the relevant `reset()`s.

Step 3 (S): replace the three staleness idioms with two captured tokens, `_LinkEpoch` (invalidated by `_cancelConnection` and `dispose`) and `_ViewEpoch` (invalidated by `_operate`, `backToSessions` and `open`), each checked as `if (!epoch.live) return;`.

**Pinned by**

Existing: test/demo_test.dart (real Connection against the in-app host), test/project_test.dart, test/terminal_input_test.dart, test/screens_test.dart (staged screens). Device-only: integration_test/session_viewer_test.dart and reconnect_soak_test.dart. Step 1's new connection_link_test.dart is the characterization suite that must exist before steps 2 and 3.

**Enables / depends on**

Pins mobile-retry-timer-1 and the Dart half of mobile-error-mapping-3. `staged` can be removed from production code once screens_test uses FakeRemote.

**Reviewer: what was re-checked**

Counts hold exactly on re-measure of apps/mobile/lib/connection.dart: 1,112 lines; 10 of 23 apps/mobile commits; 21 generation comparisons, 11 `identical(remote, _remote)`, 5 `current()`, 25 `_disposed`, 15 `_foreground`; 14 bools; the five-collection reset is duplicated at 272-276 and 1017-1021; strokes/mods/locked reset at 187-189, 587-589, 977-979. `Dial()` is built inline at 293; `Dial` and `RemoteSession` are abstract in apps/mobile/lib/src/rust/api/simple.dart:36,49 and `Failure` has a const constructor (577-582), so fakes need no codegen. .github/workflows/mobile.yml runs only `flutter test test`; no test in test/ exercises a failing link, and lat.md/test.md records the device tests as run by hand. The retry-timer bug (finding 1) is real evidence that the untested failure paths hide defects. Step 1 (injectable dial plus a characterization suite) is therefore confirmed as high value. Steps 2 and 3 hold up less well: the clusters are not as disjoint as claimed and Step 3 mostly renames a discipline that already exists.

**Reviewer: corrections**

(1) There are 7 listeners, not 6: five ListenableBuilders plus `_follow` (main.dart:59) and `_controlChanged` (terminal_screen.dart:46). (2) 'The only ways to test are the demo host or staged' is overstated: FRB already generates `RustLib.initMock(api:)` (lib/src/rust/frb_generated.dart:41) and `Dial()` goes through `RustLib.instance.api.crateApiSimpleDialNew()`, so a fake dial can be injected today with no production change. Constructor injection is still the better seam because it keeps the real Rust `linkLost`. (3) The churn receipt is initial build-out: 22 of the 23 commits fall between 2026-12-16 and 2026-12-21. (4) The host-directory cluster does touch the live link: `connect` reads `storageReady`, `saved.credential`, `saved.knows`, `saved.remember` (259, 291, 322, 353), the lifecycle handler reads `storageReady` (236), and `discover`/`_store`/`load` write the shared `error`/`status`. (5) The input cluster is read by link teardown: `_cancelConnection` derives `deliveryWarning` from `_sendingInput || _draining` (182-185) and `_poll` clears the queue on lost control (586-589). (6) The code already has exactly two staleness tokens: `identical(remote, _remote)` is the link token and `generation` is the view token (doubling as the link token during a dial, before any remote exists); `current()` adds a workspace scope on top.

**Reviewer: assessment of the proposal**

Step 1 works and is the part to do: `Connection({Dial Function() dial = Dial.new})` is behaviour-preserving, and the demo-host path (`identical(target, demoHost)` -> `dial.connectDemo()`) lets a FakeDial run with no storage, credential or VPN channel. The fake must also implement RustOpaqueInterface (dispose/isDisposed), and tests still need `RustLib.init()` because `linkLost` is a sync bridge call. Step 2 is not as mechanical as described: test/screens_test.dart writes public fields directly (`storageReady`, `saved.hosts`, `host`, `sessions`, `staged`, e.g. 45-68), so 'keeps the public getters' must include setters or an 865-line test file changes with it; a separate HostDirectory notifier moves where `error` is reported and what hosts_screen listens to, which is a behaviour change. I would limit Step 2 to `_InputQueue` and `_ProjectWatch`, after the Step 1 suite exists. Step 3 should be dropped: `_closeRemote()` (397-402) nulls `_remote` without bumping the generation and `_operate` (719) bumps the generation without touching the remote, both deliberately, so collapsing to two epoch objects is a rename with real interleaving risk and little payoff. All validation is `flutter analyze` and `flutter test`, plus device-only tests for reconnect; cargo and clippy see none of it.

## mobile-ci-gates-4: Mobile CI enforces one of two committed generators and none of the workspace's Rust lint gates; stale bridge output compiles and panics at runtime

- **Lane:** stability (Generated-code drift / missing quality gate)
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 2/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `.github/workflows/mobile.yml:40-65 (analyze; pigeon regenerate + git diff; cargo test; flutter test; no bridge codegen, no clippy)`
- `apps/mobile/README.md:99-116 (both generators 'run by hand and their output is committed')`
- `apps/mobile/rust/src/frb_generated.rs:43 (FLUTTER_RUST_BRIDGE_CODEGEN_CONTENT_HASH; read as evidence only)`
- apps/mobile/rust/src/frb_generated.rs:3501-3528 (FailureCode encoder ends `_ => unimplemented!("")`)
- `apps/mobile/rust/src/frb_generated.rs:3888-3898 (struct encoders write fields one by one)`
- apps/mobile/rust/Cargo.toml (own `[workspace]`; `[lints.rust]` has only unexpected_cfgs)
- `Cargo.toml:1-8 and :177-202 (workspace members = crates/*; clippy deny set incl. unwrap_used, panic, indexing_slicing, unimplemented)`
- `.github/actions/mobile-toolchain/action.yml (rust-toolchain step installs no clippy/rustfmt component)`
- apps/mobile/lib/connection.dart:416, :609, :665 (loops catch only `on Failure`)

**Evidence**

mobile.yml reruns pigeon and fails on a diff, with the comment 'The committed output must be what the definition produces'. flutter_rust_bridge_codegen has no such step in any workflow, the justfile or pre-commit, yet it produces four committed files from simple.rs.

Drift is not caught by compilation. Generated enum encoders end in `_ => unimplemented!("")`, so a variant added to FailureCode, AgentState, RunState, BoardQueue or TerminalKey without regenerating builds, passes cargo test and flutter analyze, and panics when first sent. Output-struct encoders write fields individually, so a new field is silently not sent. The content hash does not help either: both halves come from the same stale run, so they agree.

History shows discipline so far: 10 of the 11 simple.rs commits also touched generated files, and the eleventh changed no API. The gate is still missing.

Separately, apps/mobile/rust (about 3.4k hand-written lines) is outside the root workspace. `just clippy`, pre-commit clippy and fmt, and the workspace deny list never see it, and mobile.yml runs no clippy.

On the Dart side all three polling loops catch only `Failure`. A bridge PanicException escapes the timer callback: `_poll` and `_watchSessions` are not re-armed, while `online` stays true and the last frame stays undimmed.

**Why it matters**

Trigger: add an agent or run state in remote-core, add the matching variant and From arm in simple.rs (the compiler demands this), and forget `flutter_rust_bridge_codegen generate`. CI is green. On a phone, the first session row or project carrying the new state panics in the encoder. `remote.sessions()` throws a non-Failure, the list loop dies silently, and the screen is passed off as live. The same path applies to any future panic in the unlinted crate.

**What the auditor ruled out**

I read the README: 'CI fails if either side has been edited apart from the definition' follows the pigeon sentence and matches only the pigeon step. I grepped .github/workflows, justfile, .pre-commit-config.yaml and tools/ for flutter_rust_bridge_codegen: no hits outside docs. I confirmed the root Cargo.toml neither lists nor excludes apps/mobile/rust; it has its own `[workspace]`. The hand-written mobile Rust is currently clean by habit, with one non-test index, `bytes[index]` in parse_pin, which is bounds-safe. I could not run codegen (read-only audit), so I do not know whether committed output is in sync today. tools/lint-suppressions-allowlist.txt already lists frb_generated.rs, so the suppression ratchet does scan this tree.

**Proposed change**

1. mobile.yml: before the existing `git diff --exit-code -- .`, add `cargo install flutter_rust_bridge_codegen --version 2.13.0 --locked` (cached with the Rust cache) and `flutter_rust_bridge_codegen generate`. One diff then guards both generators.

2. mobile-toolchain: add `components: clippy, rustfmt`. mobile.yml: add `cargo fmt --manifest-path rust/Cargo.toml --check` and `cargo clippy --manifest-path rust/Cargo.toml --all-targets -- -D warnings`. In apps/mobile/rust/Cargo.toml, add a `[lints.clippy]` table with the workspace's restriction subset (unwrap_used, expect_used, panic, indexing_slicing, todo, unimplemented), with a scoped `#[allow(..., reason = ...)]` on `mod frb_generated;` in lib.rs.

3. connection.dart: give `_poll`, `_watchSessions` and `_watchProject` a final `catch (error)` that treats an unknown bridge error as a lost link (`_cancelConnection`, status 'Disconnected'), so a frozen screen is never shown as live.

**Pinned by**

The new CI step is the pin for items 1 and 2. For item 3, a Dart test with a FakeRemote whose `sessions()` throws StateError, expecting `online == false` and an error shown (needs the seam from mobile-connection-owner-2).

**Enables / depends on**

Makes mobile-error-mapping-3 (new FailureCode) and any future bridge change safe to land. Item 3 depends on the fake-remote seam in mobile-connection-owner-2 for its test.

**Reviewer: what was re-checked**

Re-read .github/workflows/mobile.yml:40-65: analyze, pigeon regenerate plus `git diff --exit-code`, cargo test/build, `flutter test test`, APK build; no bridge codegen, no clippy, no fmt. `flutter_rust_bridge_codegen` appears nowhere in justfile, .pre-commit-config.yaml, tools/ or any workflow, only in apps/mobile/README.md:103. The generated FailureCode encoder at apps/mobile/rust/src/frb_generated.rs:3501-3528 ends `_ => { unimplemented!(""); }` (5 such arms in the file), so a new output enum variant compiles without regeneration; struct encoders write fields one at a time (3888-3896), so a new output field is silently dropped. apps/mobile/rust/Cargo.toml declares its own `[workspace]` with only `unexpected_cfgs` under lints; the root Cargo.toml has `members = ["crates/*"]` and pre-commit runs `cargo fmt --all` and `cargo clippy --workspace`, neither of which reaches it. Dart side: `_poll` (connection.dart:605-619) re-arms its timer inside the try and catches only `Failure`, so any other bridge exception ends the loop while `_remote` stays set and `online` stays true; `_watchSessions` (414-431) behaves the same. Co-change history verified: 10 of 11 simple.rs commits touched generated output, the eleventh (0e711ab9) changed no API. I found no documented decision to leave bridge codegen out of CI; lat.md and spec 031 are silent on it.

**Reviewer: corrections**

(1) The codegen writes five committed files, not four: rust/src/frb_generated.rs plus lib/src/rust/frb_generated.dart, frb_generated.io.dart, frb_generated.web.dart and api/simple.dart. (2) 'Cached with the Rust cache' is wrong as configured: .github/actions/mobile-toolchain/action.yml:35 sets `cache-bin: "false"`, so a from-source `cargo install flutter_rust_bridge_codegen` would recompile on every run unless that flag changes or a separate cache step is added. (3) The need for `components: clippy, rustfmt` is real but for a reason the auditor did not give: apps/mobile/rust/rust-toolchain.toml (no components) shadows the root rust-toolchain.toml, which does list them. (4) `behavior_preserving: true` is wrong for item 3; the catch-all changes what the app does on an unknown bridge error. (5) Silent drift applies to output types only; a new field on an input struct fails to compile in the generated decoder. (6) Likelihood is low on the evidence: every API-changing commit so far regenerated.

**Reviewer: assessment of the proposal**

Workable. Couplings to handle: a new `#[allow(..., reason)]` on `mod frb_generated;` in rust/src/lib.rs needs an entry in tools/lint-suppressions-allowlist.txt, because that ratchet already scans this tree (line 1 lists frb_generated.rs). Turning on clippy `-D warnings` with restriction lints over about 3.4k previously unlinted lines will surface an unknown number of hits; tests in rust/src/demo/tests.rs and the simple.rs test module use `.unwrap()`, so the lint table must match how the workspace treats tests. Codegen reproducibility on the Ubuntu runner should be proven once on a branch before the diff gate is made blocking, since the committed output has only ever been produced on developer machines. Item 1 alone carries most of the payoff and is S once the binary is cached; items 2 and 3 are independent and can follow. Item 3's catch-all should rethrow or report the error text rather than swallow it, so a real bridge panic stays visible.

## mobile-readme-dup-5: apps/mobile/README.md is a second copy of lat.md's mobile sections plus a dated measurement log, so nearly every feature commit must edit it

- **Lane:** maintainability (Duplicated source of truth (documentation))
- **Reviewer verdict:** Partially confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 5/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `apps/mobile/README.md:3-7 (status paragraph)`
- `apps/mobile/README.md:9-73 ('Current behavior' feature list)`
- `apps/mobile/README.md:86-89 (open-gates paragraph)`
- `apps/mobile/README.md:186-261 (device-test usage mixed with five dated measurement entries)`
- `apps/mobile/README.md:263-341 (Release and Updates)`
- `lat.md/architecture.md:257-290 (Mobile Release: same content)`
- `lat.md/client.md:3854-3875 (Mobile Session Client: same feature narrative)`

**Evidence**

This answers why the README has 19 commits. 19 of the 23 commits that touch apps/mobile edit it (+398/-67 lines), and all 19 also edit lat.md, the repo's designated knowledge graph per CLAUDE.md.

The README carries four things that change per feature: a 'Current behavior' list that restates lat.md client#Mobile Session Client; a Release/Updates section that restates lat.md architecture#Mobile Release (same version-code scheme, signer check, 16 KB page check, manifest); an append-only performance journal with entries dated 2026-09-30, 12-16, 12-17 and 12-18; and App Review notes.

The two copies have already diverged. Lines 3-5 still say 'Development status: ... under validation. Input lifecycle and device verification remain release gates', while lines 265-282 say every release ships the app and phones self-update. Line 6 still refers to the 'Scribe Probe' spike app. The two documents also give different examples of the version-code rule (README '0.2.5 is 2005', lat.md '1.2.3 is 1002003').

**Why it matters**

Each mobile feature costs three prose edits (README behaviour list, lat.md client.md, lat.md test.md). The README copy has no `lat check`-style validation, so it is the one that goes stale.

**What the auditor ruled out**

I checked whether the README holds anything lat.md lacks: the build command block, the simulator and device-test invocations, the App Review notes text and the raw measurements are unique and worth keeping. I checked that CLAUDE.md names lat.md, not READMEs, as the place for architecture knowledge. I found no rule requiring the README behaviour list.

**Proposed change**

Reduce README.md to the runbook: Build, iPhone, demo test commands, run-device-test.py flags, the local release command and App Review notes. Replace 'Current behavior' and the Release/Updates prose with two links to the lat.md sections. Move the dated measurements to an append-only apps/mobile/MEASUREMENTS.md. Delete the stale status paragraphs (lines 3-7 and 86-89).

**Pinned by**

Docs only. `lat check` continues to validate the lat.md side. test/update_test.dart and test/device_test.dart read scripts and sources, not the README.

**Reviewer: what was re-checked**

The co-change facts hold: 19 of 23 apps/mobile commits edit apps/mobile/README.md and all 19 also edit lat.md, which answers the churn question (the README doubles as a behaviour list and a dated measurement journal, README.md:9-73 and 204-261). The overlap with lat.md/architecture.md:257-290 (Mobile Release) and lat.md/client.md:3854 onward is real. But the README is not simply a second copy, and other documents deliberately point at it: lat.md/test.md:337 says 'apps/mobile/README.md records how that was isolated' (the measurement narrative lives there by design); specs/031-mobile-session-client/distribution-licensing.md:112 says the signing certificate's SHA-256 'is recorded in apps/mobile/README.md'; CONTRIBUTING.md:43 names it as the contributor guide for the phone app; docs/remote-security-review.md:135 cites it by line range; mobile.yml:7 refers to it for the iPhone build. Two of the three claimed divergences do not stand, so the 'already gone stale' receipt is weak. This is a documentation-layout preference with a modest recurring cost, not a correctness risk.

**Reviewer: corrections**

(1) Numstat is +408/-67, not +398/-67. (2) 'Scribe Probe' is not a stale reference: the spike still exists at tools/mobile-client-spike and lat.md/architecture.md:163-166 and lat.md/test.md:470-492 still describe it. (3) The version-code examples do not conflict: '0.2.5 is 2005' and '1.2.3 is 1002003' are the same major*1e6 + minor*1e3 + patch rule. (4) The status paragraph (README.md:3-5) and the open-gates paragraph (86-87) are not shown to be false: shipping an APK with every release does not close the validation gates they list. (5) The signing certificate fingerprint appears only in the README and dist/ci/build-android-apk.sh, not in lat.md, so the Release section is not fully duplicated.

**Reviewer: assessment of the proposal**

Trimming the 'Current behavior' list to a link is harmless and removes most of the per-feature edit. The rest needs care: the certificate fingerprint and key-backup warning must stay in the README (spec 031 says it is recorded there) or the spec must be updated; moving measurements to MEASUREMENTS.md requires editing lat.md/test.md:337 and will invalidate the line citations in docs/remote-security-review.md:135; the status paragraphs should be confirmed stale by the owner before deletion. `lat check` validates lat.md's own links, not prose references to a README, so nothing mechanical catches a broken pointer. A smaller change with most of the payoff: replace only lines 9-73 with a short summary and a pointer to lat.md client#Mobile Session Client, and leave Build, device-test, Release and measurements where the other documents expect them.

## Examined and found sound

- Clone report keyboard.rs:63 == simple.rs:74 (TerminalKey vs NamedKey): the bridge needs its own enum for the 26 keys the phone offers, and the exhaustive `From<TerminalKey> for NamedKey` makes drift a compile error. keyboard.rs has no co-change evidence, so abstracting it would be an anti-finding.
- simple.rs as a god boundary file: its clusters (errors, keys, frame and colour, image scene, layout, project and board, dial) are additive and do not share mutable state beyond `observer`. Splitting the view structs into more `api::` modules would change generated Dart paths and every Dart import for little gain. The classifier (mobile-error-mapping-3) is the part worth fixing.
- RemoteSession lock ordering: the only nested hold is `pixels` -> `observer` (scene -> fetch_image). `attach` takes observer, previous_frame and pixels as separate statements, so each guard drops before the next lock. No AB-BA cycle.
- Cancel safety of `request()`'s `select!`: `Observer::exchange` takes the stream out of `self` for the duration of the exchange, so a dropped future drops the link and cannot leave a half-written frame; `request` then calls `disconnect()`.
- Pixel pull loop (simple.rs fetch_image): `Observer::pixels` requires `data.len() == requested length` and matching revision, id and offset, so a hostile host cannot spin the loop or overfill the buffer; retained bytes are capped at 8 MiB.
- Dart and Rust protocol constants (cells.dart style bits, underline numbers, ground colour, Kitty placeholder; device.dart `_scribe._tcp`): each is pinned by a test that reads the Rust source (test/cells_test.dart, test/device_test.dart:76-90).
- Text rules shared across the bridge: `paste_problem`, `link_lost` and `fingerprint_words` are exported as sync Rust functions and called from Dart, not re-implemented.
- test/support.dart vs integration_test/support.dart: not duplicates. The first is fakes and sample frames for widget tests; the second is on-device driving helpers (waitFor, tapVisible, addFixtureHost). The two device_test.dart and demo_test.dart pairs share names only.
- Pigeon device interface (pigeons/device.dart, MainActivity.kt, Device.swift): error codes are generated constants, wording lives once in `deviceProblem`, CI enforces regeneration, and integration_test/device_test.dart runs unchanged on both platforms.
- Demo host (rust/src/demo*): a second host-side protocol implementation, but a documented product feature (App Review path), built on the shared Request/Response types and covered by demo/tests.rs and test/demo_test.dart. Not dead weight.
- storage.dart persistence: versioned JSON, bounded and validated on load, written via AtomicFile with AES-GCM, rollback on failed save. One gap: a failed load leaves `storageReady` false for the process lifetime and the 'reset its Scribe pairing' message has no in-app reset. Low likelihood (corrupt file or lost Keystore key), so not raised as a finding.
- simple.rs `lane_views` zips a local `QUEUES` array with `Lanes::all()` positionally, and the ANSI palette repeats the desktop default theme: both are stable, low-churn and partly pinned by the demo bridge test.

## Not covered

- Nothing was executed (read-only audit). The retry-timer and session-ended paths were traced through the code, not reproduced on a device or in a test. I could not run flutter_rust_bridge_codegen, so I do not know whether the committed bridge output is in sync today.
- Read only in part: lib/terminal_view.dart, window_map.dart, key_row.dart, terminal_input.dart, update.dart, hosts_screen.dart, windows_screen.dart, board_screen.dart, project_bar.dart; rust/src/demo/{programs,screen,project,tests}.rs; ios/Runner/Device.swift and PrivacyCover.swift; most of MainActivity.kt beyond storage; android Gradle files; hook/build.dart; generate-notices.py; ios/simulator-test.sh.
- Not audited in depth: scribe-remote-core's keyboard.rs, image_scene.rs, terminal_images.rs, tls.rs and layout.rs. I read client.rs, framing.rs and parts of frame.rs, session.rs and project.rs only as far as the mobile seam needed.
- tools/mobile-client-spike (a second FRB app still in the tree and still named in the README) is outside this scope. It may be dead weight worth a look by whoever covers tools/.
- The Beads ledger has no greppable issue file in the checkout, so I could not confirm whether any finding is already tracked.
