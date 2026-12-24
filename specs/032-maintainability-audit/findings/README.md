# Findings register

All 160 findings of [the maintainability and stability audit](../audit.md), by audited scope. "Value" is the verifier's rating out of 5. "Outcome" says what this branch did; where it says "in part", the note says what is left. Each scope file has the full evidence, the verifier's corrections and the fix as proposed at the time.

## [client-view-state](client-view-state.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `client-view-state-1`: Pane-size announce protocol is decided in five places across two threads, with the 'last told the server' cache on one side only | Confirmed | 4 | Fixed |
| `client-view-state-2`: `Shared::active_session` has four writers on two threads and two meanings; the focused-session invariant is held by convention and repaired every frame | Confirmed | 4 | Fixed |
| `client-view-state-3`: One modal slot with six side-channel reply Options: opening a second dialog silently drops a server-held prompt, and a confirmed risky paste can land in the wrong session | Confirmed | 4 | Fixed |
| `client-view-state-4`: `ReaderCtx` hand-mirrors 37 of `Shared`'s 43 fields; every new reader-to-view channel is four edits | Confirmed | 2 | Fixed |
| `client-view-state-5`: Three cleanly separable sub-states hold 33 of TerminalView's 117 fields: board focus caches, config-derived style, toasts | Partly confirmed | 2 | Fixed in part: terminal settings, theme palettes and toasts have owners; chrome and bar heights stay on the view |
| `client-view-state-6`: `RestoreRuntime` is a 27-field bag driven from 34 view methods; the window-placement machine is two Option pairs plus an enum whose 'pending' predicate is recomputed at call sites | Partly confirmed | 3 | Fixed in part: placement is two state enums with one predicate; the apply and verify methods are still on `TerminalView` |

## [client-view-render-input](client-view-render-input.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `key-owner-router-1`: Keyboard owner is re-derived by hand at 7 sites; key-up and IME paths have already fallen out of step (find/dialog/vi leak to the PTY) | Confirmed | 4 | Fixed |
| `tab-strip-twin-1`: Lower region bars re-implement the titlebar tab strip in main.rs; 20 of 22 commits to one also touched the other | Confirmed | 4 | Fixed in part: both strips paint through one skeleton; each host keeps its own event wiring |
| `render-pump-1`: render() is the only pump for reconcile and outbox work: IPC sends, clipboard writes and drag cancellation happen inside the paint path | Partly confirmed | 3 | Fixed in part: the Beads outbox is drained in its own step; pane reconcile, the CI strip sync and drag cancellation still run inside `render()` |
| `drag-geometry-1`: Drag hit-testing is duplicated in main.rs: the workspace-drag update block has two copies that already diverged, and 'which tab bar is under the pointer' is answered five ways with two definitions of a top-row region | Confirmed | 3 | Fixed |
| `render-frame-mode-1`: An ambient `render_frames` field switches what focused_session() and pane_frame() mean for part of render() | Partly confirmed | 2 | Fixed |
| `grid-gesture-owner-1`: The grid's pointer-gesture owner is spread over seven state slots and three hand-ordered press/move/release chains | Partly confirmed | 4 | Fixed |

## [client-ipc-runtime](client-ipc-runtime.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `client-ipc-create-correlation-1`: CreateSession replies are matched by queue position in two separate FIFOs; one server Error or lost ack shifts every later pane/tab/launch-binding for the window's life | Confirmed | 4 | Fixed |
| `client-ipc-drain-death-2`: One panic in the pane-batch worker permanently closes the window's inbound drain; every pane freezes with only log lines, and reconnect cannot revive it | Confirmed | 3 | Fixed |
| `client-ipc-connection-scoped-state-3`: Connection-scoped server mirrors live in the window-lifetime `Shared` and are reset by hand in six places; `agent_activity` is never reset and sticks after a reconnect | Partly confirmed | 3 | Fixed |
| `client-ipc-shared-cell-4`: `ReaderCtx` hand-mirrors 37 `Shared` fields, and the mutate-then-bump and poison policies are re-written at every lock site | Confirmed | 3 | Fixed |
| `client-ipc-backend-before-window-5`: The bootstrap window and `open_new_window` start the IPC backend before the platform window exists; an open failure leaves a headless singleton holder or an orphan server window with a live shell | Confirmed | 3 | Fixed |
| `client-ipc-status-dead-channel-6`: `Shared.status` is written from 28 call sites and read by nothing, while comments and five lat.md paragraphs still treat it as on-screen feedback | Partly confirmed | 2 | Fixed |
| `client-ipc-connection-end-7`: A connection's outcome is `Result<(), String>`, so the supervisors rebuild the reason from six shared flags and the remote reader uses error strings as control flow | Partly confirmed | 2 | Fixed |

## [client-terminal-core](client-terminal-core.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `term-grid-change-chokepoint-1`: Selection/anchor validity is re-enforced by hand at each Term mutation site; resize skips it and copy can index out of bounds | Confirmed | 4 | Fixed |
| `viewport-coordinate-map-1`: Viewport-row <-> grid-line mapping is re-derived at ~12 sites from bare ints; only two know about the split-scroll pin | Confirmed | 3 | Fixed |
| `abs-row-saturation-drift-1`: 'Absolute row' anchors drift once the client scrollback ring is full; prompt marks are only shifted on TrimScrollback | Confirmed | 3 | Fixed in part: evictions are counted; marks still drift across a re-wrapping resize, ED 3 and a reconnect rebuild |
| `client-scrollback-capacity-1`: Client display ring is hard-wired to alacritty's 10,000-line default; terminal.scrollback_lines only reaches the server | Confirmed | 3 | Fixed |
| `pane-shell-per-tab-maps-1`: PaneShell keeps each tab's tree, region and focused pane in three parallel HashMaps that seven sites must update together | Partly confirmed | 2 | Fixed |
| `keybinding-action-table-1`: One bindable action is declared in about eleven places across six files, three of them string-keyed | Confirmed | 3 | Fixed |
| `grid-access-dup-1`: Unchecked grid cell readers and the WRAPLINE logical-line walk exist in 3-4 private copies, with a 6-way test fixture and test-only ports beside them | Partly confirmed | 2 | Fixed in part: private copies removed; test-only ports kept |

## [client-chrome-layout](client-chrome-layout.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `chrome-tab-strip-dual-renderer-1`: A tab strip is implemented twice (TitlebarView for top-row regions, inline TerminalView code for lower regions) and the two copies change together | Confirmed | 4 | Fixed in part: as `tab-strip-twin-1` |
| `chrome-legacy-tab-model-2`: WindowLayout/WorkspaceTree still carry the winit client's per-region tab model and event emitters; none of it is live, and fixes keep landing on it | Confirmed | 4 | Fixed |
| `chrome-pane-divider-wrong-split-3`: Dragging a pane divider whose first subtree is itself a split resizes the inner split instead (pane ratio is targeted by first leaf only) | Confirmed | 3 | Fixed |
| `chrome-split-tree-dup-4`: The binary split tree and its geometry are implemented separately for panes and for workspaces (plus a third equalize in protocol.rs), and policy changes have to be made in each | Partly confirmed | 2 | Fixed in part: as `split-tree-twins-1` |
| `chrome-restore-snapshot-version-5`: Cold-restart snapshots carry a version nobody reads, and a snapshot this build cannot parse is deleted at startup | Confirmed | 3 | Fixed |
| `chrome-window-geometry-furniture-6`: WindowGeometry has become the per-window settings bag: each new persisted field costs ~7 edits, and its save path missed the atomic-write hardening | Confirmed | 2 | Fixed |
| `chrome-restore-lock-ui-thread-7`: The restore-index lock is an unbounded sleep loop taken on the GPUI thread, and its guard deletes the lock file even when it no longer owns it | Confirmed | 2 | Fixed |

## [client-settings](client-settings.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `client-settings-key-table-1`: One setting is declared in 4-6 string-keyed places, and a missed write arm reports "Saved" | Confirmed | 4 | Fixed in part: fixed keys go through one table; typed values in place of JSON re-parsing, and section tables, are not done |
| `client-settings-ui-thread-blocking-2`: Settings server actions block the GPUI thread that also paints every terminal window | Confirmed | 3 | Fixed |
| `client-settings-transient-state-3`: Half of SettingsWindow's 52 fields are loose transient state with duplicated, diverging reset paths | Confirmed | 4 | Fixed in part: text inputs and the choice menu have owners; inline edit, key capture, colour picker and per-panel `impl` blocks remain |
| `client-settings-singleton-unwired-4`: The settings singleton's receive side and settings-state save are never called | Confirmed | 3 | Fixed |
| `client-settings-preflight-legacy-window-5`: Settings keystore probe registers a phantom legacy window on the server | Confirmed | 3 | Fixed |
| `client-settings-bounds-6`: Numeric ranges are repeated in model, apply and config, and already disagree | Partly confirmed | 2 | Fixed: ports, timeouts and similar values are bounded in settings but not clamped on load |

## [client-beads-ci](client-beads-ci.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `beads-store-workspace-state-1`: BeadsBoards keeps one workspace's board in 18 parallel collections with three hand-written, already divergent reset lists | Partly confirmed | 2 | Fixed |
| `beads-live-issues-reconnect-1`: Flow live-agent halo survives a server reconnect and can never be cleared afterwards | Confirmed | 3 | Fixed |
| `beads-terminalview-wiring-1`: TerminalView owns 8 per-workspace Beads maps kept alive by 5 order-dependent per-frame sync passes | Partly confirmed | 3 | Fixed |
| `beads-write-timeout-string-1`: Client decides 'write may have saved' by substring-matching the server's free-text failure reason | Confirmed | 3 | Fixed |
| `beads-lane-index-u8-1`: Lane is a raw u8 parallel to BeadsIssueQueue, with about 14 hand-written mapping tables and 3 duplicated pairs across board and panel | Confirmed | 3 | Fixed |
| `beads-two-store-paired-ops-1`: One issue-write and board lifecycle is split across two separately locked stores, with every edge hand-paired at the call site | Partly confirmed | 2 | Fixed: in the verifier's bounded form: one paired function, no facade |
| `beads-view-cache-diff-1`: Cached board and panel views depend on a hand-listed same_inputs and on paint-time store reads the diff cannot see; the documented 'paint runs inside the guard' rule is stale | Confirmed | 3 | Fixed |
| `beads-contract-mirror-1`: A2/A3 contract is generated to JSON but hand-mirrored three times in Rust; typography and 18 geometry keys have no Rust owner, and two docs about the gate are stale | Partly confirmed | 2 | Fixed in part: geometry and font sizes are checked against the manifest; weights, line heights and letter spacing are not |

## [client-remote-share](client-remote-share.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `remote-link-outcome-1`: A remote connection's outcome travels as Result<(), String> and supervise rebuilds the real reason from five side-channel flags | Confirmed | 4 | Fixed |
| `remote-status-sink-2`: Shared.status is write-only: the remote/LAN status-line pipeline and two pre-Hello probes feed a string nothing renders | Confirmed | 3 | Fixed |
| `remote-dial-dup-3`: Picker probe and window dial hand-assemble the same dial with different timeout, identity and error policy; local identity failures are reported as 'peer offline' | Partly confirmed | 3 | Fixed |
| `remote-conn-scoped-state-4`: Connection-lifetime remote state lives in window-lifetime stores and is reset piecemeal, differently for local and remote redials | Partly confirmed | 2 | Fixed |
| `remote-dead-api-5`: Test-only public methods in the remote/LAN lib modules are invisible to dead-code lints and to the module-level reachability ratchet | Confirmed | 2 | Fixed |

## [server-ipc-a](server-ipc-a.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `server-ipc-a-session-core-1`: LiveSession mixes shared handles with registry-locked metadata; about 10 bespoke handle bundles copy it and one copy has gone stale | Confirmed | 4 | Fixed: narrow post-authorization views are kept on purpose |
| `server-ipc-a-conn-caps-1`: Hello capability bits live in two homes behind four copy-pasted enums and a pass-through struct | Confirmed | 3 | Fixed |
| `server-ipc-a-registry-guard-1`: Config reload holds the live-session registry guard across every session's Term lock; the rule is convention-only across about 230 sites | Confirmed | 3 | Fixed |
| `server-ipc-a-message-policy-1`: 62 ClientMessage variants are classified by about ten non-exhaustive lists; authorization is opt-in | Confirmed | 3 | Fixed |
| `server-ipc-a-attachment-triple-1`: 'Connection C is attached to session S' is stored three ways and synced by hand; stale copies are why authorization re-validates in layers | Partly confirmed | 3 | Fixed |
| `server-ipc-a-writer-mutex-1`: SharedWriter is an async Mutex around a lock-free handle; it makes every send await and forces stashed second handles | Confirmed | 4 | Fixed |
| `server-ipc-a-output-module-1`: Output delivery and remote transports are owned-state clusters with no privacy boundary; their invariants are edited from thousands of lines away | Confirmed | 3 | Fixed: the remote module's boundary is looser than `output.rs` because tests reach into it |
| `server-ipc-a-accept-backoff-1`: Local accept loop spins and logs at error level on persistent accept failures; the remote loop already backs off | Confirmed | 3 | Fixed |

## [server-ipc-b](server-ipc-b.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `server-ipc-b-pty-input-1`: Local desktop input and reader replies await the PTY write inline, so one child that stops reading stdin freezes its whole window connection | Confirmed | 4 | Fixed |
| `server-ipc-b-dispatch-policy-2`: ClientMessage routing and authorization are default-allow: 7 wildcard dispatcher arms, 7 classifier fns and about 9 inline is_remote checks, with no exhaustive table | Confirmed | 4 | Fixed |
| `server-ipc-b-session-handles-3`: One new per-session shared handle costs about 8 edits: LiveSession, SharedSessionHandles, PtyReaderInputs and PtyReaderState hand-copy the same Arcs, plus 6 more projection bundles | Confirmed | 4 | Fixed |
| `server-ipc-b-rehome-4`: Three workspace re-home transactions hand-copy the per-session commit, and the copies have diverged: TransferTab never revokes a mobile input lease | Confirmed | 3 | Fixed |
| `server-ipc-b-session-defaults-5`: Session start reads config.toml from disk three times through a different loader than the reload path, so the scrollback clamp is skipped and unit tests inherit the developer's machine state | Confirmed | 3 | Fixed |
| `server-ipc-b-git-walk-6`: The .git/HEAD walk runs synchronously on Tokio workers with no bound and no negative caching, so a session whose cwd is on a hung network mount blocks ListSessions on every reconnect | Confirmed | 3 | Fixed |
| `server-ipc-b-legacy-snapshot-7`: The v4 handoff-snapshot fallback is unreachable for every accepted payload version (6..=8) but still costs a global registry write lock on every replay build | Confirmed | 3 | Fixed |
| `server-ipc-b-reload-guard-8`: handle_config_reloaded holds the live-session registry read guard across every session's Term lock await, against the documented registry rule | Confirmed | 2 | Fixed |

## [server-lifecycle](server-lifecycle.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `server-lifecycle-handoff-listener-1`: Handoff sender does blocking socket I/O inside the main select; a failed attempt parks the main thread in accept(2), and a listener error is treated as a completed handoff | Confirmed | 4 | Fixed |
| `server-lifecycle-handoff-quiesce-2`: Handoff never pauses PTY readers, although code comments and lat.md say it does; output between snapshot and old-server exit is lost to the successor | Confirmed | 4 | Fixed |
| `server-lifecycle-resize-fd-cloexec-3`: Every session's `resize_fd` is a non-CLOEXEC dup of the PTY master, so each later-spawned shell and helper inherits all earlier sessions' masters | Confirmed | 4 | Fixed |
| `server-lifecycle-handoff-wire-closure-4`: The handoff and crash-dump wire is the transitive closure of about 15 volatile types with no golden bytes; the dump fully decodes HandoffState to use two fields | Confirmed | 4 | Fixed |
| `server-lifecycle-session-meta-spine-5`: One new handed-off per-session field fans out to about nine hand-copied sites, including six full-literal test fixtures | Partly confirmed | 3 | Fixed |
| `server-lifecycle-restore-all-or-nothing-6`: Post-ACK restore is all-or-nothing: one session's dup or registration failure discards every handed-off session after the predecessor has gone | Confirmed | 3 | Fixed |
| `server-lifecycle-fd-budget-7`: MAX_SESSIONS=256 is not backed by any fd budget: about 6 fds per session against default soft limits of 1024 or 256, SCM_RIGHTS tops out at 253, and exhaustion lands on fatal or spinning paths | Confirmed | 3 | Fixed |

## [terminal-images](terminal-images.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `img-decode-gate-1`: Image decode runs inline on the PTY reader under a process-wide std mutex that every session's every read takes | Confirmed | 4 | Fixed |
| `img-orphan-definitions-2`: Definitions with server-assigned ids are never freed when their last placement goes, so the session byte ledger fills and later images are rejected with no reply | Confirmed | 4 | Fixed: see decision 9 |
| `img-kill-switch-decode-3`: The master switch and latch gate replies and publication but not decode or retention | Confirmed | 3 | Fixed |
| `img-reply-before-mutation-4`: Kitty PTY replies are planned before the mutation phase and through a lossy 19-to-8-to-3 category funnel | Confirmed | 3 | Fixed |
| `img-legacy-slots-5`: Five legacy single-slot storage fields sit beside the real retention map: two are dead, three are written only for test telemetry and keep freed images charged | Partly confirmed | 3 | Fixed in part: dead slots removed and decode slots no longer own pixels; the Sixel body copy stays because the accounting contract pins it |
| `img-framer-field-lists-6`: Framer active-string state and Kitty control fields are hand-copied across parallel types and conversion sites the compiler does not check | Partly confirmed | 2 | Fixed |
| `img-validation-ctors-7`: Nine copy-pasted validation policy constructors and a fault-injection layer live inside the production ledger | Confirmed | 2 | Fixed |
| `img-decoder-in-common-8`: The untrusted-input Kitty decoder lives in scribe-common, so every binary's dependency closure carries flate2 and the vendored PNG fork | Confirmed | 2 | Fixed |

## [server-periphery](server-periphery.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `beads-inline-dispatch-1`: Beads issue-detail and issue-write run `bd` inline on the window's serial dispatch loop, stalling keystrokes for the whole window | Confirmed | 4 | Fixed |
| `git-ref-watcher-locks-2`: git_ref_watcher holds two std mutexes across untimed `git` subprocesses, and async code takes the same mutexes on Tokio workers | Confirmed | 4 | Fixed |
| `env-store-forget-3`: env_store never forgets a closed session: forget_session is test-only, so plaintext baselines and persist tasks live for the server's lifetime | Confirmed | 3 | Fixed |
| `updater-blocking-install-4`: The updater verifies and installs synchronously on a Tokio worker, including the pkexec prompt and the wait for its own handoff | Confirmed | 3 | Fixed |
| `server-config-sources-5`: The server has no single owner of the current config: three mechanisms coexist, and five ad-hoc disk reads each invent their own failure fallback | Partly confirmed | 3 | Fixed |
| `bd-runner-dup-6`: Two copies of the bd subprocess runner, and failure classification reads a narrower error shape than the message shown to the user | Partly confirmed | 2 | Fixed |

## [server-remote-lan](server-remote-lan.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `remote-revoke-admission-toctou-1`: Revocation can be outlived by a connection whose TLS handshake preceded it: the pin is checked once at handshake and never re-validated at admission | Confirmed | 4 | Fixed |
| `remote-reconcile-edge-triggered-2`: Listener reconcile is edge-triggered on too narrow a signal: seven fail-closed exits never retry, and the only watcher reports a bool trust flip | Confirmed | 4 | Fixed |
| `remote-dispatch-denylist-3`: Remote desktops share dispatch_message with local clients and are restricted by a hand-maintained denylist; a new ClientMessage variant is remote-reachable by default | Confirmed | 4 | Fixed |
| `lan-trust-store-persistence-4`: Two copy-pasted trust stores turn any load failure into an empty store that the next write persists; no path injection, so lan/ has zero unit tests and server tests read the live state dir | Confirmed | 3 | Fixed |
| `remote-bootstrap-wire-mirrors-5`: The pre-session bootstrap contract is spelled out three times (types, refusal strings, bounded frame reader) across crates that already share a dependency edge | Partly confirmed | 2 | Fixed |
| `session-wire-closed-enums-6`: Phone protocol enums that travel host -> phone are closed: one new Refusal value makes an older phone drop the connection on every frame that carries it | Confirmed | 3 | Fixed |

## [common-protocol](common-protocol.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `common-protocol-1`: Client IPC reader treats a recoverable decode failure as fatal, while the server skips it; this is the root of the capability-bit and legacy-shim pattern | Confirmed | 4 | Fixed |
| `common-protocol-2`: Hello and Welcome are 14-field struct variants with no Default, so every capability bit edits ~15 literals in 8+ files | Partly confirmed | 3 | Fixed: with constructors for tests instead of named structs (decision 16) |
| `common-protocol-3`: Numeric config bounds are declared in three layers that already disagree, and only four keys are clamped on load | Partly confirmed | 2 | Fixed: as `client-settings-bounds-6` |
| `common-protocol-4`: Local IPC has no build identity, so compatibility shims have no retirement condition and accumulate | Partly confirmed | 2 | Fixed in part: shims are inventoried and a protocol generation is announced; no floor is enforced (decision 17) |
| `common-protocol-5`: protocol.rs mixes the two message enums with domain logic and a 2,425-line inline test module; the ratchets only pin the enums | Partly confirmed | 2 | Fixed |
| `common-protocol-6`: Config defaults are stated twice per field (serde attribute fn and hand-written Default impl) across 29 structs | Partly confirmed | 2 | Fixed |

## [wire-evolution](wire-evolution.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `server-config-veto-1`: A config.toml the new server cannot parse aborts the upgrade receiver before the handoff, then also fails the cold restart | Confirmed | 4 | Fixed |
| `client-reader-fatal-decode-1`: Client reader ends the connection on one undecodable frame; the server-side fix for the same bug class was never mirrored | Confirmed | 3 | Fixed |
| `handoff-golden-1`: Handoff decode is all-or-nothing over shared wire types, so best-effort state can veto the session transfer, and no released payload is pinned | Confirmed | 4 | Fixed |
| `enum-evolution-fanout-1`: One new value on a shared protocol enum needs a hand-written downgrade on four boundaries; capability bools are stored five ways and never retire | Partly confirmed | 3 | Fixed in part: AI-carrying frames are classified once; `#[serde(other)]` on the enums is not done |
| `restore-state-unversioned-1`: Restore snapshots carry a version nobody reads, are deleted when they fail to parse, and an unparsable index disables restore for good | Partly confirmed | 2 | Fixed |
| `handoff-v4-snapshot-dead-1`: The v4 handoff snapshot fallback is unreachable but still takes a registry write lock on every attach replay | Confirmed | 2 | Fixed |
| `state-dump-projection-1`: The crash-recovery dump is decoded with the full handoff decoder, so it fails exactly when the handoff fails, and is then deleted | Partly confirmed | 3 | Fixed |

## [async-stability](async-stability.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `handoff-readers-not-quiesced`: Handoff snapshot assumes PTY reads are paused, but nothing pauses them: output read after the snapshot is lost to the successor | Confirmed | 4 | Fixed |
| `pty-write-no-owner`: PTY writes are awaited inline with four different policies; local input and reader replies have no bound or cancellation, so one non-reading child freezes a whole window's input | Confirmed | 4 | Fixed |
| `handoff-blocking-io`: Handoff sender does blocking, unbounded, unchecked socket I/O on the main task that also runs the accept loop and signal handling | Confirmed | 3 | Fixed |
| `state-dump-inline-snapshot`: 30 s crash-recovery dump re-snapshots and re-compresses every session inline on an async worker, under each Term lock and the transfer gate | By design | 2 | No change: by design |
| `detached-task-failure-unobserved`: No supervision for long-lived tasks: a panicking PTY reader leaves a registered session nobody drains or finalizes | Partly confirmed | 2 | Fixed |
| `updater-install-blocks-worker`: Update install runs pkexec/dpkg (Linux) or hdiutil plus a 30 s sleep-poll (macOS) synchronously on a tokio worker | Confirmed | 3 | Fixed |

## [errors-and-types](errors-and-types.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `create-correlation-fifo-1`: Id-less CreateSession/CreateWorkspace plus an uncorrelated ServerMessage::Error leave three client FIFOs permanently skewed after one refused create | Confirmed | 4 | Fixed |
| `server-client-dispatch-route-2`: Server ClientMessage routing and authorization are default-allow through 16 catch-all arms; one enum mixes three connection roles | Partly confirmed | 3 | Fixed |
| `connection-caps-3`: Per-connection negotiated capabilities live as scattered bools on process-lifetime client state with a partial hand-written reset list | Partly confirmed | 2 | Fixed |
| `beads-failure-kind-4`: Beads write failures are classified by substring of a free-text reason across the IPC boundary | Confirmed | 2 | Fixed |
| `launch-id-newtype-5`: launch_id / env_envelope_id is an unvalidated wire String that is joined into filesystem paths and keystore account names | Confirmed | 2 | Fixed |
| `settings-unknown-key-ok-6`: apply_config_key returns Ok for an unrouted settings key, so the settings window reports 'Saved' for an edit that changed nothing | Confirmed | 2 | Fixed |

## [duplication-drift](duplication-drift.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `split-tree-twins-1`: Pane and workspace split trees duplicate every algorithm; a fix applied to one copy left pane-divider drag resizing the wrong split | Confirmed | 4 | Fixed in part: geometry, ratio rules and focus distance are shared; the two node types stay separate |
| `wire-tree-leaf-conventions-2`: WorkspaceTreeNode leaf conventions (parallel session_ids/pane_trees arrays, None = single pane, prune-collapses-split) are re-implemented by about 40 walkers across client and server | Confirmed | 4 | Fixed |
| `session-meta-clump-3`: Per-session retained metadata is a flat field clump copied by hand through seven production struct literals; one new field touches 14-22 files | Partly confirmed | 3 | Fixed |
| `legacy-tab-model-4`: WindowLayout/WorkspaceTree still carry the ported per-slot tab model and report events that nothing in the running client uses; a fix commit and lat.md treat it as live | Confirmed | 4 | Fixed |
| `session-rehome-triplet-5`: Three hand-copied 're-home sessions to another window' commit bodies in ipc_server.rs have drifted: TransferTab skips the input-lease revoke the other two perform | Confirmed | 3 | Fixed |
| `hook-repair-sentinel-6`: macOS decides whether AI-hook setup is current by a hand-kept sentinel in Rust that does not track the registration table or skill rendered by the setup scripts | Confirmed | 3 | Fixed: needs a macOS build to confirm |

## [dead-weight](dead-weight.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `env-store-forget-1`: EnvStoreState::forget_session is #[cfg(test)]: closed sessions leak env state and a pending persist can rewrite a deleted envelope | Confirmed | 3 | Fixed |
| `demo-chords-1`: Two visual-test demo chords ship ungated in the release client and swallow keystrokes | Confirmed | 3 | Fixed |
| `client-server-dep-1`: scribe-client links the entire scribe-server crate for one constructor and two macOS helpers | Confirmed | 3 | Fixed |
| `client-lib-pub-dead-1`: The client lib/bin split hides dead code from rustc: about 47 pub fns have no production caller while the ratchet reports 79/79 | Confirmed | 2 | Fixed |
| `stale-sunsets-1`: Workspace manifest carries gates and comments whose stated sunset has passed | Confirmed | 2 | Fixed: `cognitive_complexity` stays off (decision 15) |

## [platform-cfg](platform-cfg.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `platform-update-orchestration-1`: Linux update/cold-restart policy is implemented in bash postinst and again in Rust, with a third macOS copy; the copies already disagree | Partly confirmed | 3 | Fixed |
| `platform-server-lifecycle-2`: server_lifecycle.rs carries two cold-restart policies with different safety rules and shells out for process primitives the workspace already has | Confirmed | 3 | Fixed |
| `platform-updater-blocking-3`: Both install_update branches run minutes of blocking work on a tokio worker | Confirmed | 3 | Fixed |
| `platform-client-modes-4`: Client process modes are decided by 11 separate argv scans; the Wayland frame probe misses the helper modes and can abort an approved restart | Confirmed | 2 | Fixed |
| `platform-x11-focus-5`: X11FocusGuard puts cfg on every field and method body instead of at one module boundary | Refuted | 1 | No change: refuted by the verifier |

## [pty-cli-hooks](pty-cli-hooks.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `pty-cli-hooks-installer-hook-source-1`: setup-claude-hooks.sh ignores the --hook-source flag all three callers pass; the two installers are diverged copy-paste siblings | Confirmed | 3 | Fixed: the two installers are checked against each other instead of sharing a sourced helper |
| `pty-cli-hooks-env-capture-2`: Exported-env capture is re-implemented in five shell languages although the hook helper already inherits that environment | Partly confirmed | 3 | Fixed |
| `pty-cli-hooks-codex-toml-3`: Codex installer edits ~/.codex/config.toml by line matching; one legal TOML spelling yields a duplicate [features] table, and the inline-hooks branch that deletes hooks.json has no automated test | Confirmed | 3 | Fixed |
| `pty-cli-hooks-script-gates-4`: Regression tests for the dist/ script surface run in no gate, which is why this area keeps shipping whole-script failures | Confirmed | 4 | Fixed |
| `pty-cli-hooks-silent-contract-5`: The fail-silent hook/OSC contract is pinned only for literal --event/--provider flags; the Codex and Pi adapters and shell OSC names are outside it, and one dead OSC already ships in five shells | Confirmed | 3 | Fixed |
| `pty-cli-hooks-action-table-6`: Agent action names and their capability are kept in four unenforced copies beside the one compile-checked mapping | Confirmed | 2 | Fixed |
| `pty-cli-hooks-argv-compat-7`: Hook-helper argv value flags kept 'for one release' are still accepted 21 tags later and are used only by e2e scripts | Confirmed | 2 | Fixed |

## [test-harness](test-harness.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `test-harness-unrun-gates-1`: 19 in-process probes and the only golden wire fixture run in no automatic pipeline; the fixture gate was red for about two months unnoticed | Confirmed | 4 | Fixed: 17 probes are ignored off Linux until one green macOS run |
| `test-harness-hello-mirror-2`: About 60% of daemon.rs's recent commits are compiler-forced mirror edits: the 14-field Hello literal copied 5 times outside production and a 40-variant ignore list | Partly confirmed | 2 | Fixed: with the same constructors |
| `test-harness-visual-rig-contract-3`: A visual script's rig lives in a justfile recipe the script cannot see; 22 of 24 shared-pane scripts and all 26 wire-tap scripts never verify it, and the wire record is never truncated | Confirmed | 3 | Fixed |
| `test-harness-daemon-waits-4`: scribe-test daemon correlates replies through single 'last seen' slots and check-then-notified waits: attach confirmation is vacuous after any earlier SessionCreated | Confirmed | 3 | Fixed |
| `test-harness-ambient-config-5`: Unit tests that start sessions read the developer's real ~/.config/scribe/config.toml at four points; one flag was pinned after an incident, three are still ambient | Confirmed | 3 | Fixed |
| `test-harness-shell-helper-drift-6`: Visual scripts re-declare the same X11 helpers 25-78 times each with drifted bodies; the post-focus settle time has six values, 18 of them equal to the production debounce | Partly confirmed | 2 | Fixed in part: 12 identical helpers are shared by 46 scripts; helpers whose copies differ are left as they are |

## [build-tooling-packaging](build-tooling-packaging.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `ratchets-016-post-cutover-1`: 016 launch-gate ratchets outlived the cutover: each protocol/module change hand-edits derived numbers, and the gate metric they protect is already wrong | Confirmed | 4 | Fixed |
| `postinst-upgrade-watchdog-2`: Debian hot-upgrade watchdog treats 'readiness log line not seen in 30 s' as failure and kills the successor that already owns every PTY | Confirmed | 4 | Fixed |
| `e2e-rig-in-justfile-3`: Each E2E script's rig (timeout, shared pane, wire tap, seeded config) is declared in a bespoke justfile recipe plus a mapping table instead of with the script | Confirmed | 3 | Fixed |
| `ci-gates-gap-4`: Half the documented gates run only in an opt-in local hook; CI does not check formatting, cargo-deny, machete, secrets, the lockfile, or the root-run maintainer scripts | Confirmed | 4 | Fixed |
| `gpui-fork-no-patch-artifact-5`: gpui-retained vendors 70,641 lines to carry a ~930-line change with no machine-readable patch, no rebase procedure, and no gate over the local code | Confirmed | 3 | Fixed in part: the fork is recorded as upstream plus one checked patch; the vendored tree is still in the repository |
| `postinst-duplicates-rust-6`: postinst re-implements in root-run bash what the user-level binaries already know, and carries one-shot migrations with no sunset; its main flow has no test | Partly confirmed | 3 | Fixed in part: the Pi decision and the cold restarts are deduplicated; one-shot migrations are kept and dated |

## [mobile-app](mobile-app.md)

| Finding | Verdict | Value | Outcome |
|---|---|---|---|
| `mobile-retry-timer-1`: One Timer field serves both the 50 ms frame poll and the reconnect backoff, so scrolling the stale screen cancels auto-reconnect | Confirmed | 3 | Fixed |
| `mobile-error-mapping-3`: ClientError is classified for the phone by a wildcard and developer Display strings; the errno fix covered one variant, and a session ending tears down the whole link | Confirmed | 4 | Fixed |
| `mobile-connection-owner-2`: Connection is a 1,112-line state machine kept by convention, with no seam for failure tests; reconnect and backoff have zero CI coverage | Partly confirmed | 3 | Fixed in part: the connection has a dial tests can fail, and the noticed faults are fixed; the state machine itself is unchanged |
| `mobile-ci-gates-4`: Mobile CI enforces one of two committed generators and none of the workspace's Rust lint gates; stale bridge output compiles and panics at runtime | Confirmed | 3 | Fixed |
| `mobile-readme-dup-5`: apps/mobile/README.md is a second copy of lat.md's mobile sections plus a dated measurement log, so nearly every feature commit must edit it | Partly confirmed | 2 | Fixed |
