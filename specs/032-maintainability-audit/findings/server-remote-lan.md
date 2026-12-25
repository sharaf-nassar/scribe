# Audit findings: server-remote-lan

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Remote control stack, three layers.

(1) scribe-remote-core (portable, no scribe-common dep; scribe-common depends on IT): tls.rs = LanTls + PinningVerifier (TOFU mutual TLS 1.3, classifies peer Known/Pending via DevicePins at handshake); framing.rs = u32-BE + named msgpack with caller limit; bootstrap.rs = Preamble/Hello/Offer (first frame); session.rs = phone Request/Response protocol; client.rs = Observer (phone client, owns stream, serialized exchanges).

(2) scribe-server/src/lan: trust.rs = TrustedDevicesStore (TOML pin store) + PendingApprovals/ApprovalTicket (RAII approval holds); network.rs = gateway-MAC fingerprint, TrustedNetworksStore, 15 s poll watcher; identity.rs = keyring-sealed Ed25519 key + cached cert; discovery.rs = mdns-sd advertise/browse; tls.rs = re-export. tailnet.rs = hand-rolled Tailscale LocalAPI client (bind addresses + picker peers only).

(3) Listener lifecycle lives in ipc_server.rs (2950-4580), not lan/: RemoteControl (shared: per-transport TransportControl{enabled, caps, SeverRegistry}, both trust stores, pending approvals) + remote_supervisor task (owns RemoteListenerState x2 + RemoteRuntime{identity, discovery}; apply_tailnet/apply_lan reconcile on Notify) + remote_accept_loop/handle_remote_client (one handler for both transports: TLS -> preamble -> approval_gate -> version -> cap -> register -> serve). Phones go to session_access::serve (own Request type); desktops go to the SAME serve_connection/dispatch_message as local Unix clients with is_remote=true.

State ownership: stores behind Arc<std::Mutex>, loaded once from current_state_dir() in RemoteControl::new(); listeners owned by the supervisor task; nothing remote crosses a handoff (re-derived from config/keyring/disk). Churn is low in lan/ (6 commits) and remote-core (client.rs 8, session.rs 7); the volatile part is the ipc_server.rs glue.

## remote-revoke-admission-toctou-1: Revocation can be outlived by a connection whose TLS handshake preceded it: the pin is checked once at handshake and never re-validated at admission

- **Lane:** stability (3 invariants by convention (authorization snapshot) / 4 lifecycle race)
- **Reviewer verdict:** Confirmed; value 4/5; effort S; regression risk low
- **Auditor scores:** Severity 4/5, Likelihood 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-remote-core/src/tls.rs:196-205 (PinningVerifier::record_peer: Known/Pending decided once, inside the handshake)`
- `crates/scribe-server/src/ipc_server.rs:4076-4094 (handle_remote_client: TLS accept, then read_preamble waits up to REMOTE_HANDSHAKE_TIMEOUT = 10 s)`
- crates/scribe-server/src/ipc_server.rs:4233-4236 (approval_gate: `peer.decision == PinDecision::Known` => Proceed)
- crates/scribe-server/src/ipc_server.rs:3195-3215 (RemoteControl::register_connection: re-checks only `enabled` under the registry lock)
- `crates/scribe-server/src/ipc_server.rs:3571-3610 (revoke_trusted_device: remove pin, then sever only REGISTERED connections)`
- `crates/scribe-server/src/ipc_server/tests/session_observer.rs:617-623 (the only revoke test: an already-attached connection)`

**Evidence**

PeerIdentity.decision is a plain Copy enum captured during the TLS handshake. Registration into the sever registry happens at step 6 of handle_remote_client, after the preamble read (up to 10 s), the approval gate, the version gate and the cap. revoke_trusted_device removes the pin and then drains `by_device` for connections that are already registered. A connection that has finished TLS as Known but has not yet sent its LanHello is in neither set: it is not severed, and when its preamble arrives approval_gate still sees the stale `Known`, and register_connection only re-checks the transport `enabled` flag. `is_trusted`/`is_pinned` have exactly one production caller (TrustedDevicePins::is_pinned, ipc_server.rs:3990, handshake-time). The doc comment at 3558-3561 claims the ordering means a racing reconnect is 'never silently re-admitted', which holds only for handshakes that START after the pin removal. The disable race got exactly this treatment (comment at 3201-3206: check `enabled` under the same lock the drain uses); the revoke race did not.

**Why it matters**

Trigger path: approved device D keeps one live connection plus one parked connection that has completed TLS and is withholding its preamble (re-parked every <10 s; costs one of 64 handshake permits). Owner revokes D: pin removed, live connection severed. D observes the sever and immediately sends LanHello on the parked connection -> approval_gate Proceed -> registered -> served (window control or phone session) with no pin on disk, until the transport is disabled or the server restarts. The Settings list no longer shows D, so the owner has no handle to revoke it again. Benign clients hit the same window only by millisecond coincidence; a hostile or stolen device (the case revoke exists for) hits it deterministically. The same shape recurs whenever a new gate is added between handshake and registration, because nothing in the types says a `Known` decision is perishable.

**What the auditor ruled out**

Grepped every use of is_trusted / is_pinned / PinDecision / .decision in scribe-server, scribe-client, scribe-remote-core and apps/mobile/rust: no post-handshake re-check exists. Read serve_connection entry (4983-5049) and session_access::serve call site: neither consults the store. Read docs/remote-security-review.md item 2 (revocation confirmation): it covers persist-failure and UI confirmation, not this window. Checked lat.md/server.md:2064 ('every approve/revoke is visible on the next handshake') - consistent with the gap. Not run: derived from code reading only.

**Proposed change**

Make admission carry its own proof and re-validate it atomically with registration. (1) Replace `enum ApprovalGate { Proceed, Refused }` with `Admit(Admission) | Refused`, `enum Admission { Pinned, ApprovedNow }`. (2) Keep the `Arc<dyn DevicePins>` built in accept_context (3386) as a field of RemoteAccept (same Arc handed to LanTls::new) so tests' custom pins keep working. (3) register_connection takes `admission` and `&dyn DevicePins`; after `conns.insert` and still under the registry lock, if `admission == Pinned && !pins.is_pinned(&device_id)` remove the entry and return `Err(AdmissionRefused::Revoked)` (handler answers LanRefusal::Declined); return type becomes Result<u64, AdmissionRefused{Disabled,Revoked}>. Ordering argument: revoke = remove pin THEN drain registry; admit = insert THEN check pin, so one side always observes the other. Lock order connections(tokio) -> trusted_devices(std, no await) is new but acyclic: revoke releases the store lock before touching the registry. (4) Fix the comment at 3558-3561.

**Pinned by**

Existing: an_approved_phone_attaches_over_tailscale_and_a_revoke_reaches_it, authenticated_lan_observer_uses_real_client_and_honors_sever (session_observer.rs:605-623) must stay green. New characterization test in the same file: DevicePins backed by an AtomicBool; complete TLS with a raw LanTls::connect, flip the pin off + call sever_device_connections, then write the LanHello and assert a refusal frame and conn_limit permits restored.

**Enables / depends on**

Gives finding remote-dispatch-denylist-3 a typed admission value to hang per-connection authority on; unblocks the 'confirmed revocation' work in docs/remote-security-review.md item 2.

**Reviewer: what was re-checked**

Re-read every cited site in crates/scribe-server/src/ipc_server.rs and crates/scribe-remote-core/src/tls.rs; the race holds as described. tls.rs:196-205 classifies Known/Pending once inside the handshake and stores it in a plain PeerIdentity. ipc_server.rs:4076 accepts TLS, 4092 waits for the preamble (read_preamble 4329-4351, bounded by REMOTE_HANDSHAKE_TIMEOUT = 10 s at 2147), 4234 passes a stale `Known` straight through approval_gate, and register_connection (3195-3215) re-checks only `enabled`. revoke_trusted_device (3571-3610) removes the pin, then sever_device_connections (3739-3754) drains only registered connections on both transports. A connection that finished TLS but has not sent LanHello is in neither set. The only production is_pinned caller is TrustedDevicePins at 3990; no post-handshake check exists in serve_connection or session_access::serve (grepped is_trusted / is_pinned / PinDecision / .decision across crates/ and apps/mobile/rust). The doc comment at 3558-3561 ('never silently re-admitted') is true only for handshakes that start after the pin removal. The one revoke test (tests/session_observer.rs:617-623) covers an already-attached connection. Not in .beads/interactions.jsonl, specs/017 or specs/022. Not executed; derived from reading.

**Reviewer: corrections**

(1) The auditor says docs/remote-security-review.md item 2 does not cover this window. Its acceptance paragraph does name 'pending approvals and in-progress connections' as cases to verify, and item 5 notes that the preamble clock starts after TLS. The requirement is anticipated there, but the mechanism is not identified and nothing is tracked. (2) The window per parked connection is at most 10 s after its TLS completion, so the attacker must keep rolling parked connections; the finding says this. (3) A separate hazard beside this one: TrustedDevicesStore::revoke (lan/trust.rs:275-286) updates memory only after the file write succeeds, so a failed write leaves the pin in memory while the connections are still severed. That is review item 2, not this finding.

**Reviewer: assessment of the proposal**

The fix works and the ordering argument is sound (revoke: remove pin, then drain; admit: insert, then check pin). I checked the interleavings and one side always sees the other.

It can be smaller in two ways:
- The pin re-check does not need to run under the registry lock. Doing it right after register_connection returns gives the same guarantee, avoids a new nested lock order (tokio connections lock, then std trusted_devices lock) and leaves register_connection's signature alone.
- No new Admission enum is needed. `peer.decision == PinDecision::Known` already distinguishes a pinned device from one approved a moment ago; the approved-now case must skip the re-check because persist_trusted_device can fail.

Hidden coupling: three tests build RemoteAccept by struct literal with their own DevicePins (tests/session_observer.rs:199, 506, 583: FixturePhones, ApprovedPhone). A direct check against control.trusted_devices would refuse every test phone, so the check must go through the same DevicePins Arc. Either add the field to RemoteAccept as proposed (three literals to update) or add a small `LanTls::is_pinned(&DeviceId)` accessor in remote-core, since LanTls already holds `pins`.

is_pinned takes a std mutex that revoke/approve hold across an fsync in spawn_blocking. The TLS verifier already does this on an async worker, so it is not a new class of blocking. On refusal the handler must deregister and drop the permit, as the existing unwind at 4135-4139 does. The proposed characterisation test (AtomicBool pins, raw LanTls::connect, flip, then LanHello) is feasible with existing fixtures.

## remote-reconcile-edge-triggered-2: Listener reconcile is edge-triggered on too narrow a signal: seven fail-closed exits never retry, and the only watcher reports a bool trust flip

- **Lane:** stability (4 lifecycle stability (edge-triggered reconcile, no retry))
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Severity 3/5, Likelihood 3/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- crates/scribe-server/src/ipc_server.rs:3900-3924 (remote_supervisor loop: re-applies only on `control.reload.notified()`)
- `crates/scribe-server/src/ipc_server.rs:3247-3268 (apply_tailnet: LocalAPI error / no addresses / identity unavailable -> stop, return)`
- `crates/scribe-server/src/ipc_server.rs:3330-3345 (apply_lan: no address / identity unavailable -> deactivate, return)`
- crates/scribe-server/src/ipc_server.rs:3359-3364 (apply_lan: stop, start, `bound.is_empty()` -> return, advert and peer handle left as they were)
- `crates/scribe-server/src/ipc_server.rs:3641-3644 (start: every bind failed -> transport inactive)`
- crates/scribe-server/src/lan/network.rs:442-464 (spawn_network_watcher: calls on_change only when `trusted_now != last_trusted`)
- `crates/scribe-server/src/ipc_server.rs:3891-3899 (watcher spawned unconditionally for the life of the supervisor)`

**Evidence**

request_reload has exactly four production callers: ConfigReloaded (11693), add/remove trusted network (3515, 3549) and the watcher's trust-flip callback (3897). apply_tailnet/apply_lan have 7 exits that leave an ENABLED transport down (tailscaled unreachable, empty tailnet IP list, keyring/identity unavailable x2, no physical-LAN address, all binds failed x2) and none schedules another attempt. apply_lan's own comment (3356-3358) says a 'roam or DHCP renew' is handled by rebinding, but the watcher only compares a bool, so an address change on a still-trusted network (dock/undock Wi-Fi<->Ethernet behind the same gateway, DHCP lease change, trusted-A -> trusted-B faster than one 15 s sample) never pokes: the listener stays bound to an address the machine no longer has and mDNS keeps advertising it. The watcher also runs `netdev::get_interfaces()` on the blocking pool every 15 s for every server even with both remote toggles off (the default), contradicting its doc ('abort it on ... LAN-disable'). The repo has already documented this bug class once: docs/solutions/runtime-errors/edge-triggered-hover-cache-goes-stale.md.

**Why it matters**

Concrete failure: user enables Remote over Tailscale, later logs in and opens Scribe before the Tailscale daemon/app is up (or before the keyring is unlocked, or during an upgrade handoff while the predecessor still holds the TCP port, or while the tailnet address is not yet on the interface). apply_tailnet logs one warn and returns; nothing re-runs it. Settings still shows the toggle on; the machine is unreachable remotely until someone edits config on the machine itself, which is exactly what a remote user cannot do. Every future input to the reconcile (new address source, new prerequisite) inherits the same hole because the trigger set is maintained by hand, separately from the function that reads the inputs.

**What the auditor ruled out**

Enumerated all request_reload/notify callers by grep and read each. Read specs/014 tasks.md T006 (watcher must make roam go dormant - satisfied) and lat.md/server.md:1936-1938 ('failing closed if either is unavailable'; no retry is described or promised, and no doc says retry is deliberately absent). Checked specs/014 research.md:229 ('netdev macOS gateway-MAC may be zero if neighbor cache is cold - add a probe/retry'): the LAN trust path gets a retry via the poll, tailnet/identity/bind do not. Not verified by execution: whether an upgrade handoff actually loses the bind race, and whether tailscaled reports TailscaleIPs while stopped; the startup-ordering and keyring cases do not depend on either.

**Proposed change**

Make the supervisor level-triggered and delete the separate watcher. (1) apply_tailnet/apply_lan return `enum Reconcile { Off, Converged, Retry(&'static str) }` instead of (). (2) In remote_supervisor replace the bare `reload.notified().await` with `tokio::select! { () = control.reload.notified() => {}, () = tokio::time::sleep(RECONCILE_INTERVAL), if cfg.remote.enabled || cfg.remote.lan.enabled => {} }` (RECONCILE_INTERVAL = network::DEFAULT_NETWORK_POLL_INTERVAL). Both apply fns are already idempotent when bound to the same port+address set (3271-3276, 3349-3354), so a periodic pass is a no-op when converged and a rebind when the address set moved. (3) Keep the last Reconcile per transport in RemoteListenerState and log warn only when the reason changes. (4) Delete spawn_network_watcher + evaluate_current_trust (network.rs:436-479) and the `_network_watcher` block: apply_lan's lan_activation_snapshot already performs the same netdev read and trust match, so default-off servers stop polling entirely. (5) On `bound.is_empty()` in apply_lan call runtime.stop_advertising() and publish_lan_peers(None).

**Pinned by**

No test covers the supervisor loop today (apply_* call real tailscaled/netdev/keyring). Existing accept-path tests in ipc_server/tests/session_observer.rs are unaffected. Needed: a paused-time unit test of the wait (`select!` wakes on interval only when a transport is enabled) and of the warn de-duplication; the address-change and late-tailscaled cases need the manual quickstart (specs/014 quickstart scenarios 2-3) or the lan-peer e2e stand-in.

**Enables / depends on**

Removes one detached task and one callback seam; makes 'what triggers a reconcile' a non-question for future transports or prerequisites.

**Reviewer: what was re-checked**

Re-read the supervisor and both apply functions in crates/scribe-server/src/ipc_server.rs. The loop at 3900-3924 re-applies only on `control.reload.notified()`. request_reload has exactly four callers (3515, 3549, 3897, 11693), confirmed by grep. I count the same seven exits that leave an enabled transport down with no retry: apply_tailnet lookup error (3249-3255), empty address list (3257-3263), identity unavailable (3265-3268); `start` with every bind failed (3641-3644) reached from tailnet; apply_lan no address (3330-3336), identity (3342-3345), and `bound.is_empty()` (3362-3364). The last leaves the old mDNS advert and peer handle in place after `stop`. The watcher at crates/scribe-server/src/lan/network.rs:442-464 calls on_change only on a bool flip, so an address change on a still-trusted network never pokes, although apply_lan's comment at 3356-3358 says a 'roam or DHCP renew' rebinds. The watcher is spawned unconditionally (3891-3899) and runs netdev::get_interfaces via spawn_blocking every 15 s (network.rs:63, 107-109, 469-474) even with both toggles off; its doc says the caller can abort it on LAN-disable and nothing does. lat.md/server.md:1936 says only 'failing closed if either is unavailable'; no document says the missing retry is deliberate. Not in .beads, specs/017 or specs/022. The tailnet path has no trigger other than ConfigReloaded, and crates/scribe-server/src/tailnet.rs:130 simply returns the LocalAPI address list. A server started before Tailscale is connected therefore stays unreachable until someone edits config locally. Not executed.

**Reviewer: corrections**

(1) tokio's interval fires its first tick at once and the watcher baseline is `false`, so on a trusted network the watcher pokes one extra reconcile right after startup. LAN gets one free early retry; tailnet gets none. (2) The LAN 'trusted but no physical address' exit (3330) is nearly unreachable, because trust and addresses come from the same netdev snapshot (network.rs:167-173) and a fingerprint needs an interface with an IPv4 subnet. The realistic exposures are the three tailnet exits, the identity/keyring exits and bind failure. (3) A config load failure (3917-3919) is an eighth no-retry exit, though it leaves the listeners unchanged rather than down.

**Reviewer: assessment of the proposal**

The direction is right, but a blind 15 s level-triggered pass has hazards the proposal does not address:
- **Keyring.** RemoteRuntime::identity (3782-3792) calls lan::identity::load_or_generate whenever identity is None. That reads the OS keyring, and on first run generates and seals a key. The code notes this needs an interactive keyring. Retrying every 15 s against a locked Secret Service or Keychain can raise repeated unlock prompts or repeated key generation attempts. Identity failures need a long backoff, or a retry only on an explicit reload.
- **Log spam.** The warn! calls sit inside the callees (`start` 3636-3642, `identity` 3787, apply_tailnet 3250/3258), not at the Reconcile return, so remembering the last Reconcile per transport does not de-duplicate them.
- **Cost while enabled.** Each pass reads config from disk (3901) and makes a LocalAPI call with a 5 s timeout (tailnet.rs:47, 210). The two applies run in sequence, so a wedged tailscaled delays the LAN reconcile on every pass.

Deleting the watcher is sound: apply_lan's lan_activation_snapshot does the same read, and gating the timer on the enabled flags stops the default-off polling. Item (5), stop_advertising plus publish_lan_peers(None) when nothing bound, is a correct independent fix.

A smaller alternative gets most of the payoff:
- Have the watcher report a change in the (trusted, address set) snapshot instead of a bool.
- Add a retry timer only while a transport is enabled and `state.running.is_none()`, with backoff.

No test covers the supervisor loop and apply_* call the real tailscaled, netdev and keyring, so this cannot be fully validated by cargo test.

## remote-dispatch-denylist-3: Remote desktops share dispatch_message with local clients and are restricted by a hand-maintained denylist; a new ClientMessage variant is remote-reachable by default

- **Lane:** maintainability (1 change amplification + 3 authorization-before-dispatch by convention)
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/ipc_server.rs:6744-6838 (dispatch_message: one match for local and remote, wildcard tail)`
- `crates/scribe-server/src/ipc_server.rs:6240-6254 (requires_window_control: 9-variant allowlist of controller-gated messages)`
- `crates/scribe-server/src/ipc_server.rs:7713-7726 (is_app_lifecycle_request + early return in dispatch_window_message)`
- `crates/scribe-server/src/ipc_server.rs:6827-6831, 6902-6912, 7624-7634, 11274-11277, 12501-12509 (per-arm / per-handler is_remote checks)`
- `crates/scribe-server/src/ipc_server.rs:7125-7127 (CloseWorkspace: no window, controller or remote check) with crates/scribe-server/src/workspace_manager.rs:243-259`
- `crates/scribe-server/src/ipc_server.rs:7761-7770 and 11925-11963 (DispatchAction -> RunAction to the window's current controller)`
- `crates/scribe-server/src/ipc_server.rs:7092-7094, 7747-7752, 7784-7786 (ConfigReloaded, CheckForUpdates, ListReleases, EnvPreflight: no remote check)`
- `crates/scribe-server/src/ipc_server.rs:5013-5049 (pre-Hello path: remote is allowlisted to Hello + ListWindows)`

**Evidence**

ClientMessage has 60 variants (protocol.rs:895). Before Hello a remote connection is allowlisted (only Hello/ListWindows; everything else closes). After Hello it flows through the same dispatch_message as a local client, and the remote policy is expressed three different ways: a match-arm guard (6827), early returns inside individual handlers (6907, 7722, 11274, 12501), and helper predicates (7629). `git log -G is_remote -- ipc_server.rs` lists 18 commits; nearly every feature since remote landed (Beads writes, CI IPC, agent screen reads, workspace transfer, tab drag, mirror) had to hand-wire its own answer. Instances where nobody did: (a) DispatchAction is not in requires_window_control, so a connection displaced by a takeover - the exact case the comment at 6752-6757 says must be barred - can still make the CURRENT controller's client run ClosePane/CloseTab/NewWindow/SwitchProfile via RunAction; (b) CloseWorkspace closes any empty workspace by id on any window; (c) ConfigReloaded, CheckForUpdates, ListReleases and EnvPreflight (an OS-keyring probe on the owning machine) are answerable by a peer although is_app_lifecycle_request's doc says a peer 'may send none' of the app-level requests. By contrast the phone path is safe by construction: it has its own Request enum (remote-core session.rs:10) and cannot express a ClientMessage.

**Why it matters**

protocol.rs is a top-3 hotspot (62 commits since July) and ipc_server.rs has 123. Each new ClientMessage variant compiles and is served to approved remote devices unless its author remembers one of three idioms; review cannot see an omission because the omitted check is not in the diff. Today the blast radius is limited because an approved desktop may take control anyway, but the security review (item 4) explicitly anticipates view-only/guest roles, at which point every unclassified variant becomes a privilege bug that has to be found by audit.

**What the auditor ruled out**

Read specs/013 contracts/remote-protocol.md 'Semantics over the remote link': it lists session/workspace messages as byte-identical and transient no-Hello actions as local-only; it does not grant app-level requests (updates, keyring preflight, config reload) to peers. Read the handlers for each cited instance to confirm no inner check (handle_dispatch_action, close_workspace, handle_config_reloaded, handle_check_for_updates, handle_list_releases_msg, handle_env_preflight, session_message_is_authorized). Verified the trust-management variants (RevokeTrustedDevice etc.) are safe post-Hello only because they fall through to a logging catch-all (6836 -> 6739), i.e. by accident of the wildcard. specs/017 audit item 17 concerns attach fan-out, not this. Not found in .beads/interactions.jsonl.

**Proposed change**

Add child module crates/scribe-server/src/ipc_server/remote_policy.rs with `pub(super) enum RemoteAccess { LocalOnly, Peer }` and `pub(super) fn remote_access(msg: &ClientMessage) -> RemoteAccess` as an EXHAUSTIVE match with no `_` arm, so adding a variant to ClientMessage fails to compile until it is classified. Call it once at the top of dispatch_message: `if context.is_remote && remote_access(&msg) == LocalOnly { debug!; return }`. Step 1 (behavior-preserving): encode today's effective behavior exactly (LocalOnly = the variants that currently return early or fall to the logging arm for remote) and delete is_app_lifecycle_request, the 6827 guard and the 6907 check in favour of the table; keep handler-level checks that also depend on share state. Step 2 (separate, deliberate behavior change): move ConfigReloaded, CheckForUpdates, ListReleases, EnvPreflight to LocalOnly, add DispatchAction to requires_window_control, and scope CloseWorkspace to `window_contains_workspace(context.window_id, ..)`. Ratchets: nothing moves out of protocol.rs/main.rs/input.rs, so check-reachability and check-parity-inventory are untouched.

**Pinned by**

Existing server tests named in docs/remote-security-review.md reproduction list (filters `a_remote_claim`, `withholds_remote`, `a_remote_participant`, `remote_viewers`, `session_input::`, `session_observer::`). Add one table test that builds each ClientMessage variant and asserts its RemoteAccess class, plus (step 2) a displaced-connection DispatchAction test beside the existing takeover tests.

**Enables / depends on**

Prerequisite for any view-only/guest role (security review item 4); shrinks dispatch_message; pairs with a typed Admission from remote-revoke-admission-toctou-1.

**Reviewer: what was re-checked**

Re-read dispatch_message (crates/scribe-server/src/ipc_server.rs:6744-6838), requires_window_control (6240-6253, nine variants), is_app_lifecycle_request and dispatch_window_message (7714-7798), the pre-Hello path (4983-5064) and each cited handler. Remote and local share the post-Hello match. Remote policy is spread over a match guard (6827-6828), handler-level early returns (6907, 7722, 11274, 12501) and helper predicates (7629). `git log -G is_remote` on the file gives 18 commits and the file has 63 `is_remote` occurrences.

The instances hold by code:
- handle_dispatch_action (11925-11963) checks only that the target is the sender's own window, then sends RunAction to share.controller_writer(). DispatchAction is not in requires_window_control, so a displaced connection can drive the current controller's client.
- CloseWorkspace (7125-7127) calls WorkspaceManager::close_workspace (workspace_manager.rs:243-259), which checks only that the workspace is empty.
- handle_config_reloaded (11619), handle_check_for_updates (8953), handle_list_releases_msg (8961) and handle_env_preflight (12136) have no remote check.

The phone path uses its own Request enum and cannot express a ClientMessage. Not dispositioned in specs/017 or specs/022, and not in .beads.

**Reviewer: corrections**

(1) ClientMessage has 62 variants (protocol.rs:895-1378), not 60. (2) The doc on is_app_lifecycle_request (7711-7713) and lat.md/server.md:1152 name exactly QuitAll, TriggerUpdate and DismissUpdate. Remote reachability of CheckForUpdates, ListReleases, EnvPreflight and ConfigReloaded is therefore an undecided policy, not a contradiction of documented intent. (3) The trust-management variants are not safe 'by accident of the wildcard' in a remote-specific way. They are first-frame transient messages for local clients too (is_transient_first_frame, 5133-5154) and are ignored after Hello for everyone; the remote pre-Hello path is a real allowlist (5027-5047). The valid point is that nothing typed says so. (4) The CloseWorkspace scoping gap applies equally to local windows. (5) As the auditor concedes, the DispatchAction gap grants nothing an approved desktop cannot already get by taking control again; the value is preventing the next omission.

**Reviewer: assessment of the proposal**

An exhaustive `remote_access(&ClientMessage)` in a child module is the right forcing function. It moves nothing out of protocol.rs, main.rs or input.rs, so the reachability and parity ratchets are untouched.

Constraint the auditor missed: clippy's too-many-lines threshold is 80 (clippy.toml:3), and rustfmt puts one or-pattern per line. A two-arm match over 62 variants is about 68-70 lines today, so it breaks the limit after roughly ten more variants. Fixing that with `#[expect(clippy::too_many_lines)]` would trip the lint-suppression ratchet (`just lint-suppressions`, tools/check-no-new-lint-suppressions.sh). Plan the shape up front, for example one exhaustive match that returns a small family enum which the existing sub-dispatchers consume, so the table and the routing match are the same match.

Step 1 is behaviour-preserving only if LocalOnly is exactly:
- the six variants guarded today: QuitAll, TriggerUpdate, DismissUpdate, ListRemotePeers, ListLanPeers, LanApprovalDecision;
- the set that already falls to the logging arm for everyone.

The compiler cannot check the classification. A Peer message put in LocalOnly would silently drop a remote feature, and the existing remote tests do not cover all 62 variants. The proposed table test only restates the table.

Step 2 is a deliberate behaviour change. Before making ConfigReloaded LocalOnly, check whether the desktop client sends it on remote links (scribe-client/src/ipc_bridge.rs:1482). Keep the handler-level checks that depend on share state (CI dismissal, Beads detail, agent prompt, mirror ownership).

A smaller first step with most of the payoff: add DispatchAction to requires_window_control and fold the three predicate helpers into the one exhaustive table.

## lan-trust-store-persistence-4: Two copy-pasted trust stores turn any load failure into an empty store that the next write persists; no path injection, so lan/ has zero unit tests and server tests read the live state dir

- **Lane:** stability (6 persistence evolution + 1 duplicated decision + 8 test seam)
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk low
- **Auditor scores:** Severity 2/5, Likelihood 2/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- crates/scribe-server/src/lan/trust.rs:173-205 (TrustedDevicesStore::load/read: any error -> default(); `version != STORE_VERSION` is an error)
- `crates/scribe-server/src/lan/trust.rs:288-293, 533-595 (persist + write_toml_atomic + private-perm helpers)`
- `crates/scribe-server/src/lan/network.rs:328-360, 428-433, 481-543 (the same code again, different error enum)`
- `crates/scribe-server/src/lan/identity.rs:287-321 (load_or_remint_cert / write_cert: third persistence path, non-atomic tokio::fs::write, cached cert never checked against the key)`
- `crates/scribe-server/src/ipc_server.rs:3115-3116 (RemoteControl::new hard-wires both stores to current_state_dir())`
- `crates/scribe-server/src/ipc_server.rs:19695 and ipc_server/tests/session_observer.rs:197, 504, 582 (tests construct RemoteControl::new())`

**Evidence**

trust.rs and network.rs each carry ~110 identical lines: Persisted* {version, owner, updated_at_ms, items}, read() with the same version/owner gates, persist(), write_toml_atomic, ensure_private_parent, create_private_file, 2x2 cfg'd permission fns, private_temp_path, unix_time_ms (clone report network.rs:500 == trust.rs:552 is the visible tip). Both `load()` map EVERY failure - EACCES/EIO, a TOML typo, a missing required field, `version != 1`, owner mismatch - to an empty in-memory store with a warn, keeping `path`. The next successful approve/add_current then atomically replaces the unreadable file with a one-record document. The exact-equality version gate means the first STORE_VERSION bump makes every old binary (rollback after an upgrade, or the other slot of a blue/green install) treat the store as empty and overwrite it; and adding any non-`#[serde(default)]` field to TrustedDevice/TrustedNetwork silently empties every existing install. The repo already fixed this class for config (commit 49cd57d6; comment at scribe-common/src/config.rs:2355-2357: 'a truncated file that the next load parses as defaults and the next save persists'). Because load() takes no path, crates/scribe-server/src/lan has 0 #[test] in 2,041 lines, and every server test that builds IpcServerState reads the developer's real lan_trusted_*.toml - the class recorded in docs/solutions/environment/server-tests-read-the-live-user-config.md. The same atomic-private-write routine exists 6 times repo-wide (also env_store/store.rs:198, state_dump.rs:298 'duplicated intentionally', scribe-client restore_state.rs:248, scribe-common config.rs:2358) with drifted details (create_new vs truncate, ms vs ns temp names).

**Why it matters**

Failure is fail-closed for security (devices must be re-approved, LAN goes dormant) but destroys user state without a copy: one unreadable load followed by one approval permanently loses every other pin and the forensic original. The evolution trap is what makes future change expensive: any schema change to either store needs migration logic written twice, with no test harness, and a mistake is invisible in tests (fresh stores) and only shows up as 'all my devices need approving again' in the field. The identity cert cache has the mirror problem: a truncated or foreign lan_device_cert.der is returned as-is forever (NotFound is the only re-mint trigger).

**What the auditor ruled out**

Read both load() doc comments: falling back to empty is deliberate ('never wedges startup or silently trusts a stranger') - the fallback is fine, overwriting the unread file is the part nobody decided. Looked for quarantine/backup handling anywhere in scribe-server/scribe-common (`.corrupt`, `.bak`, quarantine): none. Confirmed single-writer (server flock) so concurrent writers are not the issue. state_dump.rs:296-297 documents its copy as intentional to avoid the env-store path layout; that reason does not apply between the two lan stores. docs/remote-security-review.md item 2 covers revoke persist failure only. Did not verify how rustls reacts to a cert/key mismatch.

**Proposed change**

New private module crates/scribe-server/src/lan/private_store.rs: `struct PrivateTomlFile { path: Option<PathBuf>, read_only: Option<StoreFileError> }` with `fn open<D: StoreDoc>(path: Option<PathBuf>) -> (Self, D)` and `fn write<D: StoreDoc>(&self, next: &D) -> Result<(), StoreFileError>`; `trait StoreDoc: Serialize + DeserializeOwned + Default { const VERSION: u32; fn version(&self) -> u32; fn owner(&self) -> &str; }`. It owns the single copy of write_toml_atomic and the permission helpers (create_new temp). Load policy: NotFound -> default; `version > VERSION` -> default + read_only (writes return Err(NewerStore), file untouched); parse/owner/older-version failure -> rename the file to `<name>.unreadable` once, then default. TrustedDevicesStore/TrustedNetworksStore keep their public API, gain `open(path: Option<PathBuf>)`, and `load()` becomes `open(state_dir path)`; their duplicated tails (trust.rs:531-595, network.rs:481-552) are deleted and both error enums wrap StoreFileError. Add `RemoteControl::with_stores(devices, networks)`; the test fixture at ipc_server.rs:19695 and session_observer.rs use `open(None)` (already supported: path None = in-memory). In identity.rs, re-mint when the cached cert's SPKI hash != derive_device_id(key) and write it through the same atomic helper.

**Pinned by**

Nothing pins the stores today (0 tests in lan/). Write first, against the current code via a temp-dir `open(path)`: approve/list/revoke round-trip, re-approve keeps first_seen, add_current idempotence (needs fingerprint injected or tested at matches_any level), persist failure leaves memory unchanged. Then new-behavior tests: unreadable file is preserved, newer version is read-only. E2E tests/e2e/visual/settings-trust.sh covers the Settings round-trip.

**Enables / depends on**

Makes revoke/approve outcomes testable, which the 'confirmed revocation' work in docs/remote-security-review.md item 2 needs; gives a future STORE_VERSION 2 a single migration point; stops server tests depending on the developer's live state dir.

**Reviewer: what was re-checked**

Re-read crates/scribe-server/src/lan/trust.rs (173-205, 243-293, 531-595), lan/network.rs (328-360, 428-433, 481-552) and lan/identity.rs (203-217, 287-319). Both load() functions map every non-NotFound failure, including a version or owner mismatch, to a default document while keeping `path`. persist() then writes `next`, built from that empty data, over the original file. So one failed load plus one approve or add_current destroys the unread file. The write tails are the same code with a different error enum and fallback file name. load_or_remint_cert returns cached bytes unchecked and re-mints only on NotFound; write_cert is a plain tokio::fs::write. RemoteControl::new (ipc_server.rs:3115-3116) hard-wires both stores to current_state_dir(), which resolves to the real per-user state dir (scribe-common/src/app.rs:150-160, 182-184). The server test fixture (ipc_server.rs:19695) and tests/session_observer.rs:197, 504, 582 call RemoteControl::new(), so tests read the developer's live trust files. There are 0 #[test] in lan/*.rs (2,041 lines). The config precedent is real: commit 49cd57d6 and the comment at scribe-common/src/config.rs:2355-2357. The six atomic-write copies exist (trust, network, env_store/store.rs:198, state_dump.rs:298, scribe-client restore_state.rs:248, config.rs:2358). No quarantine or backup handling exists. Not tracked in .beads, specs/017 or specs/022.

**Reviewer: corrections**

(1) `behavior_preserving: true` is wrong for the proposal as written. Renaming to `.unreadable`, read-only mode on a newer version and re-minting the cert on SPKI mismatch are all new behaviour. Only the de-duplication, `open(path)` and `RemoteControl::with_stores` are behaviour-preserving. (2) 'No path injection, so zero unit tests' overstates the cause: network.rs has pure cores (fingerprint_from_interfaces, network_matches, physical_lan_addrs_from) that could be tested today and are not. (3) Tests only read the live stores. I found no test that approves, revokes or adds a network, so no test writes to the developer's trust store. (4) Churn is very low: trust.rs has two commits ever and network.rs one. The maintainability half is weak by the rubric; this stands on the stability and test-seam points. (5) On the cert question the auditor left open: the lockfile pins rustls 0.23.46, whose with_single_cert rejects a certificate/key mismatch as far as I recall (not checked in source). If so, a foreign or truncated cached cert makes every accept fail with a Config error logged at debug (ipc_server.rs:4080), with no self-heal. That would make the identity point somewhat stronger than stated, at low likelihood.

**Reviewer: assessment of the proposal**

The proposal works but is over-scoped for two stores that never change. Smaller cuts:
- **Shared write helper.** A `lan/private_store.rs` with a free `write_toml_atomic<T: Serialize>(path, &T)` and the permission helpers removes the duplicated tail without a StoreDoc trait. Both error enums already have Io and Serialize variants.
- **Test seam.** Add `open(path: Option<PathBuf>)` on each store and `RemoteControl::with_stores`, then move the test fixtures to `open(None)`. This is purely additive.
- **Stop the overwrite.** In each load(), on a non-NotFound failure either rename the file aside once or clear `path` so persist returns NoStateDir. That is a few lines per store.

The read-only-on-newer-version mode is speculative until a STORE_VERSION 2 exists. If added, the Settings UI must show why approve or revoke fails, because those handlers are fire-and-forget (ipc_server.rs:3494-3551).

One thing the new-behaviour tests must settle: `open(None)` makes persist fail with NoStateDir, so approval persistence fails in tests that exercise it. None do today.

The identity re-mint check is reasonable but separate; keep it out of the store refactor.

## remote-bootstrap-wire-mirrors-5: The pre-session bootstrap contract is spelled out three times (types, refusal strings, bounded frame reader) across crates that already share a dependency edge

- **Lane:** maintainability (1 hand-mirrored wire types / duplicated framing)
- **Reviewer verdict:** Partially confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-remote-core/src/client.rs:93-98 (private BootstrapReply mirroring ServerMessage::LanApprovalPending/LanApprovalResult, refusal as Option<String>)`
- `crates/scribe-remote-core/src/client.rs:580-598 (refusal_words / auth_error match five string literals)`
- `crates/scribe-common/src/protocol.rs:1892-1901, 2760-2774 (ServerMessage::LanApprovalResult, LanRefusal with rename_all = snake_case)`
- `crates/scribe-remote-core/src/bootstrap.rs:6, 31-39 (PREAMBLE_LIMIT, Preamble::LanHello mirroring ClientMessage::LanHello at protocol.rs:1269)`
- `crates/scribe-server/src/ipc_server.rs:2115, 4550-4564 (REMOTE_PREAMBLE_MAX_BYTES = 8 KiB again; read_bounded_handshake = third copy of the frame reader)`
- `crates/scribe-remote-core/src/framing.rs:21-48 and crates/scribe-common/src/framing.rs:30-86 (two full implementations of u32-BE + named msgpack)`
- `crates/scribe-client/src/lan_dial.rs:224-232 (desktop dialer reads approval frames with the 64 MiB read_message)`

**Evidence**

The server writes approval replies as scribe_common ServerMessage (ipc_server.rs:4360, 4380-4382); the phone decodes them as a private look-alike enum and then matches the refusal on the literals "disabled", "busy", "declined", "not_trusted_network", "incompatible_version" - i.e. on the serde spelling of LanRefusal's five variants. The only cross-crate pin is the approved-path handshake in session_observer.rs:523 and the preamble test at session_observer.rs:645-670; the five refusal strings are tested only against themselves (client/tests.rs:276). A rename or a sixth LanRefusal variant compiles everywhere and reaches phones as ClientError::Protocol ('server sent an unexpected response'). The frame format has three readers with three different bounds (64 MiB shared, caller-limit in remote-core, 8 KiB private in ipc_server) and two definitions of the 8 KiB preamble cap; the side that forgot the bound is the desktop dialer, which reads replies from a host it has not verified (NoServerPins, lan_dial.rs:100-133) under the 64 MiB budget, while the server's comment at 4544-4549 explains why the pre-auth read must not use that budget. scribe-common already depends on scribe-remote-core (Cargo.toml:13), so a single definition is reachable without a new edge.

**Why it matters**

Any change to the bootstrap exchange (a new refusal reason, a field on the result, a different cap, a framing fix like the flush added in 872925f5) must be made in up to three places in three crates, one of which ships on phones on its own schedule; the compiler helps with none of them. scribe-common/src/framing.rs has 3 fix commits already (b8467a5c, df81b803, 872925f5), each of which had to be judged by hand against the remote-core copy.

**What the auditor ruled out**

Checked why remote-core does not use scribe-common's framing: remote-core must stay free of scribe-common (lib.rs:1 'No PTY, GUI, filesystem or host service'; it is the phone's dependency), and the dependency runs common -> remote-core, so the duplication is avoidable in that direction only. Checked the two readers' semantics before proposing a merge: remote-core rejects length 0 as Limit, common lets it reach the decoder so the dispatcher can skip the frame (framing.rs:26-29 contract) - a merged primitive must keep that distinction. The preamble mirror IS pinned (session_offer_still_refuses_on_a_legacy_server), so that half is sound; the reply half is not.

**Proposed change**

(1) Move BootstrapReply to scribe_remote_core::bootstrap as `pub enum Reply`, and add `impl LanRefusal { pub const fn wire_name(self) -> &'static str }`-style single table by defining `pub enum RefusalName` constants there; keep the phone's tolerant `Option<String>` decode but source the literals from that table. Add one test in scribe-server (it sees both crates), modelled on session.rs:408 agent_states_travel_under_their_fixed_names: for every LanRefusal variant, encode ServerMessage::LanApprovalResult with scribe_common::framing::write_message, decode with bootstrap::Reply, assert the phone maps it to a non-Protocol error. (2) Add `pub async fn read_preamble(reader) -> Result<Hello, WireError>` to bootstrap.rs (framing::read::<Preamble,_>(.., PREAMBLE_LIMIT)); delete REMOTE_PREAMBLE_MAX_BYTES and read_bounded_handshake from ipc_server.rs and call it from read_preamble (4329). (3) Add `scribe_common::framing::read_message_bounded(reader, limit)` (the existing body with a limit parameter; read_message = bounded(MAX_MESSAGE_SIZE)) and use it with PREAMBLE_LIMIT in lan_dial::handshake.

**Pinned by**

session_offer_still_refuses_on_a_legacy_server and silent_tcp_peer_cannot_hold_a_tls_handshake_slot (session_observer.rs), mutual_tls_verifies_host_before_session_data... (remote-core client/tests.rs), lan_dial::tests preamble test (scribe-client/src/lan_dial/tests.rs:23-34), framing tests in both crates; plus the new cross-crate refusal table test. Only observable delta: a zero-length preamble closes as Limit instead of a decode error (both close bare).

**Enables / depends on**

A bounded desktop-side bootstrap read is a prerequisite for the host-verification work in docs/remote-security-review.md item 1 (same pre-trust phase).

**Reviewer: what was re-checked**

The facts check out. crates/scribe-remote-core/src/client.rs:93-98 is a private look-alike of ServerMessage::LanApprovalPending/LanApprovalResult. client.rs:580-598 matches the serde spellings of LanRefusal (scribe-common/src/protocol.rs:2759-2773, snake_case), and anything else becomes ClientError::Protocol. The only test of those strings is self-referential (client/tests.rs:276), and no test in scribe-common pins the LanRefusal wire names. ipc_server.rs:2115 repeats the 8 KiB cap from bootstrap.rs:6, and read_bounded_handshake (4550-4564) is a third frame reader that already decodes remote-core's Preamble type. scribe-common depends on scribe-remote-core (Cargo.toml:12). The desktop dialer reads approval frames with the 64 MiB read_message (scribe-client/src/lan_dial.rs:228).

The mechanism is weaker than presented:
- An old phone cannot know a new refusal word wherever the table lives, so a shared table only guards renames and omissions at build time.
- The duplicated code is nearly static: bootstrap.rs and remote-core framing.rs have two commits in total, and scribe-common framing.rs has seven ever.
- The bounded desktop read buys little, because the desktop never verifies the host (NoServerPins, lan_dial.rs:100-106). The same host can send `approved: true` and then a 64 MiB frame on the session path.

**Reviewer: corrections**

(1) BootstrapReply already lives in scribe-remote-core. Moving it to bootstrap.rs is cosmetic; the missing piece is a cross-crate pin, not the type's location. (2) The claim that the three scribe-common framing fixes each had to be judged against the remote-core copy is not evidenced. The remote-core writer has flushed since it was written, and the two readers deliberately differ on zero-length frames, as the auditor notes. (3) Part 3 is described as a prerequisite for review item 1 (host verification). It is adjacent to that work, not required by it.

**Reviewer: assessment of the proposal**

Trim to the two parts that pay.

**Server preamble read.** Replace read_bounded_handshake and REMOTE_PREAMBLE_MAX_BYTES with `scribe_remote_core::framing::read::<Preamble, _>(reader, PREAMBLE_LIMIT)` inside read_preamble. The only deltas are the error type in a debug log and a zero-length frame closing as Limit instead of a decode error; both close bare. session_offer_still_refuses_on_a_legacy_server and silent_tcp_peer_cannot_hold_a_tls_handshake_slot pin it.

**Refusal names.** Pin them without widening remote-core's public surface. The proposed scribe-server table test needs BootstrapReply and auth_error exported. Two golden tests avoid that:
- one in scribe-common asserting each LanRefusal variant's serialised name;
- one in remote-core client/tests.rs decoding hand-written LanApprovalResult bytes for each name, including the extra `version_mismatch` field the server sends, and asserting a non-Protocol error.

Skip part 3, or defer it to the host-verification work where it becomes meaningful. apps/mobile/rust is a separate workspace (the root Cargo.toml excludes it), so any remote-core API change must also be compiled against that manifest; the trimmed version changes no public API.

## session-wire-closed-enums-6: Phone protocol enums that travel host -> phone are closed: one new Refusal value makes an older phone drop the connection on every frame that carries it

- **Lane:** stability (6 wire evolution across an independent release boundary)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 2/5, confidence 3/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-remote-core/src/session.rs:189-210 (Refusal: 16 unit variants, no fallback)`
- `crates/scribe-remote-core/src/session.rs:232-256 (ControlRole, ControlStatus { refusal: Option<Refusal>, role })`
- `crates/scribe-remote-core/src/session.rs:314-320, 373-376 (Response::Frame carries ControlStatus; Response::Refused/Shutdown carry Refusal)`
- `crates/scribe-remote-core/src/client.rs:519-532 (exchange: a decode error disconnects and surfaces ClientError::Wire)`
- `crates/scribe-remote-core/src/session.rs:142-144, 168-187 (ai_state deliberately sent as a name so older peers tolerate new states)`

**Evidence**

The phone app and the desktop update on separate schedules, and the session protocol's stated evolution tools are additive: Welcome capability flags (layout, project), #[serde(default)] fields, and SESSION_VERSION for breaks. The module already applies the tolerant pattern once - SessionEntry.ai_state is an Option<String> with AgentState::named() returning None for unknown names, pinned by agent_states_travel_under_their_fixed_names - but Refusal, ControlRole and InputOutcome are plain serde enums. ControlStatus (with `refusal`) rides in every Response::Frame, so a desktop that starts emitting a 17th Refusal in control status makes framing::read::<Response> fail on an older phone for every frame of that session; exchange() treats that as a wire failure and tears the connection down. apps/mobile/rust/src/api/simple.rs:181 already has a catch-all (`ClientError::Refused(_) => FailureCode::Refused`), so the UI layer is ready for an unknown reason; the decoder is what cannot represent one.

**Why it matters**

The next time someone adds a refusal reason on the desktop (the enum has 16, several tied to features still moving: approval, sharing, control) the change passes every test in the workspace, because both ends are built from the same commit, and breaks installed phones in the field with an opaque 'invalid session message' disconnect rather than a refusal. The only correct alternative available today is a SESSION_VERSION bump, which locks old phones out entirely for what should be an additive change.

**What the auditor ruled out**

Checked history: Refusal/ControlRole/InputOutcome have not gained a variant since fe1d8559 (2026-10-21), so this is latent, not observed - likelihood scored accordingly. Checked that requests are capability-gated (client.rs Announced; 'One it did not announce must never be sent') - that protects phone -> host, not new values inside responses to requests the phone already makes. Checked rmp-serde named encoding: unit variants travel as strings, so #[serde(other)] applies. Did not inspect the Dart side or frb_generated mirrors.

**Proposed change**

Add `#[serde(other)] Unknown` as the last variant of Refusal and of ControlRole (treat Unknown role as Observer in ControlStatus::yours/pending), leaving InputOutcome closed (it is only ever a reply to this phone's own Input and `Uncertain` is the safe reading - or give it the same fallback mapped to Uncertain). No server change. Add a golden-bytes test in session.rs beside agent_states_travel_under_their_fixed_names: decode a hand-written msgpack Response::Frame/Refused carrying reason "some_future_reason" and assert it yields Unknown rather than a decode error; add one fixture per existing variant name so a rename is caught.

**Pinned by**

agent_states_travel_under_their_fixed_names (session.rs:408) as the pattern; remote-core client tests (client/tests.rs) and server session_observer/session_input tests for unchanged behavior; new unknown-value fixtures.

**Enables / depends on**

Lets future refusal/control reasons ship as additive desktop changes without a SESSION_VERSION break.

**Reviewer: what was re-checked**

Re-read crates/scribe-remote-core/src/session.rs. Refusal (189-210, 16 unit variants), ControlRole (232-243) and InputOutcome (277-283) are closed serde enums. ControlStatus carries `refusal: Option<Refusal>` and `role` (245-256) and rides in every Response::Frame; Response::Shutdown and Refused carry Refusal directly. client.rs:512-532 turns any decode error into a disconnect plus ClientError::Wire. `git show` of the enum at each of the seven commits touching session.rs confirms no variant was added since fe1d8559, so the risk is latent, as the auditor says.

The strongest evidence is one the auditor missed. The same crate already uses the proposed pattern for exactly this reason: project.rs:26-39 has `RunState { ..., #[serde(other)] Unknown }` with the comment 'so that a phone older than its host still reads everything else in the reply', pinned by a_run_state_this_build_predates_reads_as_unknown (project.rs:222-228) using rmp_serde. That shows `#[serde(other)]` works on a named-msgpack unit enum here, and that the team treats independent phone releases as a real boundary. Refusal and ControlRole simply were not given the same treatment. Not tracked in .beads or specs.

**Reviewer: corrections**

(1) The in-repo precedent (project.rs:36-38 and its test) should be cited as the pattern; the ai_state-as-string approach is the older variant of the same idea. (2) 'Did not inspect the Dart side or frb_generated mirrors': apps/mobile/rust/src/frb_generated.rs has no occurrence of Refusal, so it is not bridged and no codegen is needed. apps/mobile/rust/src/api/simple.rs:1237-1245 and :181 already have catch-all arms, and no exhaustive match on ControlRole exists in the mobile adapter. (3) The fix only helps phones built after it ships; phones already installed still break on a 17th value. That argues for doing it before the next refusal is added. (4) Server usage (grep of ipc_server/*.rs) shows which Refusal values the host emits today; ControlStatus.refusal is the field every Frame carries.

**Reviewer: assessment of the proposal**

Works as proposed and matches house style.
- Add `#[serde(other)] Unknown` last on Refusal and ControlRole. Consider `#[serde(skip_serializing)]` on it, or simply never construct it on the host, so 'unknown' never goes onto the wire.
- ControlStatus::yours() and pending() compare against Holder and Pending, so an Unknown role already reads as a non-holder observer without extra code.
- InputOutcome can stay closed or map to Uncertain; either is defensible.
- New exhaustive matches on Refusal in the root workspace are caught by the compiler.
- The mobile adapter is a separate workspace (root Cargo.toml excludes apps/mobile), so compile it too: `cargo test --manifest-path apps/mobile/rust/Cargo.toml`. I found no exhaustive matches there.
- Add the golden decode test beside the RunState one: a hand-written Response::Frame or Refused carrying an unknown reason, plus one fixture per existing name.

No server behaviour changes.

## Examined and found sound

- tls.rs internal duplication (231-251 vs 283-303): the same three delegating methods are required separately by rustls's ServerCertVerifier and ClientCertVerifier traits; 16 lines, never stubbed, documented in the module header. Not a shared decision that can drift independently of a rustls API bump.
- LAN vs Tailscale listener lifecycle: not duplicated. One start/stop/disable/register_connection/remote_accept_loop/handle_remote_client parameterized by `Transport`; apply_tailnet and apply_lan differ only in address source and mDNS. The comment at ipc_server.rs:4067-4070 records that the separate Tailscale handler was already merged (b3cff891).
- Phone authorization: session_access::serve speaks remote-core's own Request enum, so a phone cannot express a ClientMessage at all - allow-list by type. This is the model finding 3 proposes for desktops.
- remote-core Observer::exchange (client.rs:512-557): takes the stream out of self for the duration, so a cancelled or timed-out exchange drops the stream instead of leaving a half-written frame for reuse; pinned by cancelling_input_discards_the_stream_and_cached_control.
- session_access::next_request (session_access.rs:313-336): the framed read is pinned and re-awaited after the lease-expiry branch, so the select! does not lose a partially read frame.
- PendingApprovals/ApprovalTicket (trust.rs:375-477): cap, per-hold timeout and Drop-based slot release; std mutex never held across an await. Sound.
- register_connection vs disable (ipc_server.rs:3195-3215): `enabled` is checked under the same lock sever_all_connections drains under, so a connection cannot linger past a transport disable. Sound (and the pattern finding 1 extends to revoke).
- network.rs lan_activation_snapshot: trust and bind addresses come from one netdev snapshot, so they cannot disagree within a pass. Sound.
- discovery.rs is_physical_lan vs network.rs is_lan_gateway_iface: different questions (peer on a local subnet vs gateway-anchored trust), not one decision made twice.
- tailnet.rs hand-rolled HTTP/1.1 + base64: a recorded decision (research D2), bounded by a 5 s deadline and a 4 MiB cap, fail-closed, 2 commits ever. No defect found; a dependency swap would be an anti-finding. (dechunk has no unit test - noted, not a finding.)
- Hex encoders x4 (trust.rs:483, identity.rs render_hex, remote-core fingerprint.rs:8, ipc_server.rs:4420) and DeviceId alias x2: trivial, never co-changed; not worth a finding.
- scribe-common framing write_server_message BinaryOutput views: capability-gated per peer with a legacy round-trip test; the deserialization-is-recoverable contract is documented and honored by the dispatcher.
- Preamble::LanHello vs ClientMessage::LanHello mirror: pinned in both directions by session_offer_still_refuses_on_a_legacy_server (session_observer.rs:645-670).

## Not covered

Nothing was executed (read-only, no cargo): findings 1 and 2 are derived from code reading; the handoff bind race and tailscaled's stopped-state address reporting mentioned in finding 2 are unverified and not load-bearing. Not examined in depth: scribe-remote-core keyboard.rs (1,119 lines) and its reported clones with apps/mobile/rust/src/api/simple.rs:74 and scribe-client/src/input.rs:11; palette.rs, fingerprint.rs word list, frame.rs, layout.rs, project.rs and the image_* modules; ipc_server/session_access.rs and mobile_control.rs beyond the request-read path; scribe-client lan_dial.rs beyond handshake(); discovery.rs resolve/pick-address helpers (372-445); tailnet.rs macOS sameuserproof discovery (389-490); the Dart app and frb-generated mirrors. For finding 3 I read the handlers for the cited unguarded variants but did not audit all 60 ClientMessage variants' handlers; two of the is_remote sites (ipc_server.rs:9014, 10947) were seen only in grep output. rustls's behavior on a cert/key mismatch (finding 4, identity cache) was not verified.
