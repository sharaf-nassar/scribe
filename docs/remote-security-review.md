# Remote security review

Snapshot: `c8fb8aa768cf83f0a143ef86047c23205d93bafc`. Scope: Scribe desktop Remote, LAN discovery, Tailscale, sharing, and the mobile session client. This is a defensive review of the design, implementation, existing tests and release evidence. Priorities below are release recommendations, not exploit ratings.

**Decision: keep Remote opt-in for personally controlled machines. Before recommending desktop Remote for sensitive terminals, require host verification on the connecting desktop and a confirmed result for revocation.** The host checks which client is connecting. Only the mobile client also remembers which host it intended to reach. Disconnecting a device and removing its permission to come back are separate operations. For mobile, resolve the independent Rust advisory check before release.

## What approval means

| Decision | Effect | What it does not establish |
| --- | --- | --- |
| Enable Tailscale or LAN | Starts that listener when its prerequisites are met. Both default off. | Membership of the same Tailscale account, or permission to enter a terminal. |
| Mark a LAN trusted | Allows LAN listening and discovery on a matching physical network. | Identity of any machine on the network. |
| Approve a device | Remembers the requesting public key on the host, across both routes. An approved client can see terminal information before it can type. | A one-time invitation, permission for just one window, or proof of the human using that device. |
| Take control | One desktop controls a window. A phone can request a session lease. The default phone policy is **At once**. | An owner confirmation for every desktop takeover or phone claim. |
| Share | Eligible attached desktops and phones can type concurrently. | A view-only guest role. **Ask this computer** applies to phone claims in Take control only. |
| Reclaim, disable, revoke | Reclaim changes the writer. Disable stops one route. Revoke targets a device across both routes. | Reclaiming a window or turning off one route does not erase a remembered device. Forgetting a host on a phone is not host-side revocation. |

Sources: `crates/scribe-common/src/config.rs:2134-2247`, `crates/scribe-client/src/settings/model.rs:494-555`, `crates/scribe-server/src/ipc_server.rs:3707-3726,4043-4142,6240-6257`, `crates/scribe-server/src/ipc_server/{session_access.rs:510-561,mobile_control.rs:516-570}`, `apps/mobile/lib/storage.dart:154-165`.

## Release priorities

### 1. Verify the host on every desktop connection

**High priority, explicit difference in trust policy.** The shared TLS implementation requires TLS 1.3, verifies handshake signatures and reports the public key identity. This proves possession of a key. It does not by itself tell the client that the key belongs to the intended computer. The desktop deliberately supplies `NoServerPins` and ignores the returned peer identity. Both the window picker and the later window connection use that dialer. The host's approval prompt verifies the other direction. Comparing the requesting desktop's words on the host does not verify the host on that desktop.

This matters even after a successful pairing: a user needs assurance that the terminal receiving their next command or paste is the same computer they chose. Tailscale adds independent network protection, but the Scribe desktop policy is the same on either route. LAN names, mDNS metadata and the picker's preference for a same-name LAN route are discovery hints only. The accepted first-use tradeoff in spec 014 FR-006 concerns approval of the requesting device. It does not supply continuity for the host.

**Required outcome:** Adopt the mobile client's expected-host check before the desktop application preamble. Confirm a new host against its independently displayed fingerprint, persist the full identity, and require an explicit decision to replace a changed key. Keep outbound host trust separate from permission to connect inbound. Bind the picker, spawned window, manual dial, route changes and reconnect to the same verified identity. A recognized host at a new address should not need new approval just because its address changed.

**Acceptance:** With local test identities, verify an unknown or changed host receives no application preamble until confirmed, and that a matching saved host works through probe, attach and reconnect. An unattended reconnect must stop on change. Use the existing mobile fixture as the reference.

Evidence: `crates/scribe-remote-core/src/tls.rs:18-45,216-246,272-299,378-401`; `crates/scribe-client/src/lan_dial.rs:77-149`; `crates/scribe-client/src/main.rs:15624-15648,17349-17406`; `crates/scribe-remote-core/src/client.rs:125-159` and `client/tests.rs:7-76`; `specs/014-lan-remote-control/spec.md:251-274`.

### 2. Confirm revocation, including persistence and disconnection

**High priority, operator assurance.** Settings writes a revoke request, closes the socket and refreshes state separately. It displays “Revoked” after a successful general refresh without checking that the specified key disappeared. A failed device-list query is represented as an empty list. On the server, the trust store updates its in-memory state only after writing the new file. If that write fails, the server logs the failure and still signals existing connections to close. The underlying approval can remain. An interrupted connection is therefore insufficient evidence of durable revocation.

**Required outcome:** Return a correlated result after the host has processed removal and initiated severing on both routes. Distinguish removed, already absent, and failed. Show an unknown state on a failed list read. Do not report disconnected until termination is confirmed. Apply the same acknowledgment rule to removing a trusted network. Keep older local clients compatible. On storage failure, surface a retry and a clear containment action.

**Acceptance:** Verify successful removal survives a fresh store load, ends only the selected device's connections on both routes, preserves host PTYs and unrelated viewers, and requires approval on the next connection. Include unsuccessful storage and refresh results, pending approvals and in-progress connections. None should display unverified success. Existing sever tests exercise the disconnect helper; the Settings fixture checks the outgoing message. Neither alone proves this full sequence.

Evidence: `crates/scribe-client/src/settings/server_action.rs:375-395,416-446`; `crates/scribe-client/src/settings/window.rs:3015-3044,3067-3102`; `crates/scribe-server/src/lan/trust.rs:275-292`; `crates/scribe-server/src/ipc_server.rs:3543-3583,3711-3726`; `crates/scribe-server/src/ipc_server/tests/session_observer.rs:534-565`; `tests/e2e/visual/settings-trust.sh:430-442`.

### 3. State the local account boundary explicitly

**Important deployment constraint.** The OS keyring protects the desktop device key at rest. For compatibility with macOS Keychain permissions, the local server also supplies private key material to the desktop dialer over owner-only IPC. The server checks the peer UID and uses private socket and directory permissions. This design trusts programs running as the user's account. It does not give the key hardware-backed or non-exportable semantics. Remote connections are excluded from the local identity and trust-management helpers.

Use a dedicated OS account when programs under the same account are outside the intended trust boundary. For stronger key custody, keep the private key operation in the server or platform key service and give desktop clients a connection or a narrowly scoped signing operation. Treat any local IPC recording and crash diagnostics as sensitive. Never include key bytes in logs, fixtures or support bundles.

Evidence: `crates/scribe-server/src/lan/identity.rs:1-20,185-215`; `crates/scribe-server/src/ipc_server.rs:4600-4610,4693-4717,4978-5010,5524-5557,6809-6812`; `crates/scribe-client/src/lan_dial.rs:14-22,107-122`.

Mobile stores its own credentials and host pins, not the desktop's private key. Android uses an Android Keystore wrapping key and an encrypted no-backup file. The key requires an unlocked device on API 28 and later. iOS uses a non-synchronizing, unlocked-this-device-only Keychain item. These are at-rest protections for software credentials, not evidence of non-exportable signing. The saved model excludes terminal history and pending input.

Evidence: `apps/mobile/lib/storage.dart:85-165`, `apps/mobile/android/app/src/main/kotlin/dev/scribe/scribe_mobile/MainActivity.kt:261-302`, `apps/mobile/ios/Runner/Device.swift:13-58`.

### 4. Make the scope of consent visible before approval

**Policy decision.** The approval dialog defaults to Decline and displays the requester's label, route, fingerprint and a same-name warning. The decision is broader than that particular route or window. Mobile catalog entries can include titles, working directories, workspace names, shell and AI state. Session previews and terminal output are sensitive even before input is granted. The single-controller default prevents simultaneous typing, not future takeover.

Show the persistence, cross-route scope and current typing policy in the approval decision. For sensitive work, choose **Take control** and **Ask this computer** for phones. Do not present this as read-only access. If collaboration with less-trusted people becomes a requirement, specify and enforce separate view and input permissions before advertising guest access.

PTY output is another trust boundary. Desktop OSC 52 clipboard reads default to prompt, writes to allow, and focus gating for writes is off. In Share, session clipboard actions target the owner. Exclusive mobile input suppresses these actions; shared typing retains desktop policy. Consider prompting for writes during Remote use, and denying reads when not needed. Confirm behavior with the actual controlling desktop and the owner during sharing.

Evidence: `crates/scribe-client/src/lan_approval.rs:80-97,160-191`; `crates/scribe-client/src/dialog.rs:756-775`; `crates/scribe-server/src/ipc_server/session_access.rs:360-390,510-561`; `crates/scribe-common/src/config.rs:1030-1055`; `crates/scribe-server/src/ipc_server.rs:13400-13453,13532-13582`; `specs/031-mobile-session-client/spec.md:216-225`.

### 5. Give connection setup a complete time budget

**Availability control.** The server has separate per-route limits of 64 handlers and 8 admitted connections, a shared pool of 4 approval holds for up to 2 minutes, an 8 KiB preamble and a 10-second preamble read deadline. The pending permit stays with the handler for its lifetime. The preamble clock starts after TLS. The desktop's 5-second TCP connect limit also ends before TLS, and its approval wait relies on the other side. These are stage limits, not an end-to-end setup deadline. Established desktop output queues bound PTY backlog at 4 MiB and total queued data at 16 MiB or 8,192 frames.

Use explicit cancellable deadlines for the TLS exchange and initial replies on both endpoints. Keep human confirmation on its own longer timer, as the mobile client does. Verify with controlled clocks that cancellation and expiry release all permits, and that local sessions remain responsive. Preserve the separate admitted limits. Do not promise fully independent route capacity while both routes share the human approval pool.

Evidence: `crates/scribe-server/src/ipc_server.rs:2031-2107,3974-4010,4043-4062,4200-4251,4296-4318`; `crates/scribe-server/src/lan/trust.rs:305-312`; `crates/scribe-remote-core/src/tls.rs:333-371`; `crates/scribe-client/src/lan_dial.rs:127-166`; `crates/scribe-remote-core/src/client.rs:31-34,139-157`.

### 6. Make the access record usable for device loss

The `scribe_server::remote_audit` target records decisions and connection lifecycle. Desktop acceptance includes a short device identifier. Mobile observer acceptance and disconnect use the display label, and the mobile preamble carries the name the phone reports: the name its owner gave it on Android, only “iPhone” or “iPad” on iOS 16 and later, and “Scribe mobile” when it reports none. A label alone cannot distinguish two phones. Approval persistence failures and revocation failures are warnings rather than confirmed lifecycle outcomes.

Use a stable locally scoped device reference and a separate connection reference on each decision, admission, control change, removal and disconnect. Include route, profile, outcome and reason. Render display names as untrusted data. Keep terminal text, clipboard data, credentials and raw session tokens out of the record. Verify that an operator can distinguish two same-label devices through a revoke and reconnect without needing a terminal transcript.

Evidence: `crates/scribe-server/src/ipc_server.rs:2126,3543-3583,4110-4124,4250-4275,4416-4433,4804-4808,4855-4858`; `crates/scribe-remote-core/src/client.rs:147-153`.

## Operating guidance until those changes land

- Prefer the Tailscale route with LAN disabled unless discovery is needed. Restrict effective tailnet grants to intended principals and the configured host TCP port (default 46061). Check for broader grants too. A machine appearing in the picker is not proof of ownership.
- On LAN, enable only on private networks under your control. The gateway MAC and subnet decide activation, not identity. mDNS advertises a hostname, protocol version and stable device identifier. Compare the requesting device's fingerprint through an independent channel. On mobile also compare the host's fingerprint. The current desktop cannot perform that second check for you.
- For a lost approved device, disable **both** routes on the host while confirming removal. Revoke the device on every host that approved it, remove its Tailscale access where applicable, and verify the host's trusted-device list and audit record before restoring access. If the list is unavailable or the store reports an error, leave access disabled. Assess credentials that were visible in open terminals separately. Revocation does not erase content already seen.

## Checks run against this revision

**75 focused Rust tests passed, 0 failed, 1 ignored.** The ignored `mobile_device_fixture` needs the Android integration driver. These are local tests, including real mutual TLS on loopback. No live listener, trust setting, keyring, remote machine or production server was changed as part of the review.

| Scope | Passed | What this establishes |
| --- | ---: | --- |
| Remote core with `client` feature | 5 | Mobile host pin before preamble, stream disposal on failure or cancellation, shared input, address classification and refusal text. |
| Server | 36 | Desktop and mobile authority, control transitions and stale input, route-specific sever and per-device sever helpers, version refusal, selected local-only actions and peer mapping. |
| Desktop client | 26 | Default decline, collision hint, approval handshake messages, picker behavior, displacement and reclaim. These tests do not demonstrate server-key continuity. |
| Mobile Rust adapter | 8 | Fingerprint display and parsing, paste restrictions, retry classification and rendering helpers. |

Reproduction from the repository root:

```sh
cargo test --frozen -p scribe-remote-core --features client --lib client::tests
cargo test --frozen -p scribe-server --lib -- session_observer:: session_input:: remote_version_mismatch a_remote_claim local_share_join remote_viewers withholds_remote a_remote_participant
cargo test --frozen -p scribe-server --lib -- session_control::tests tailnet::tests
cargo test --frozen -p scribe-client --lib -- lan_dial:: remote_dial::
cargo test --frozen -p scribe-client --lib -- lan_approval::tests remote::tests remote_chrome::tests
cargo test --frozen --manifest-path apps/mobile/rust/Cargo.toml --lib -- api::simple::tests
cargo deny --locked check advisories
cargo deny --manifest-path apps/mobile/rust/Cargo.toml --locked check advisories --disable-fetch
```

### Mobile dependency gate failed

The second advisory check reused the database fetched by the first (RustSec snapshot `c5d0516f`). The root workspace passed under its existing `deny.toml:32-90` exceptions, with yanked-version warnings for `async-executor`, `clipboard-win` and `pin-project-lite`. That check does not cover `apps/mobile/rust`, a separate workspace with its own lockfile. Its check returned two errors:

- **Tokio 1.53.1** (`apps/mobile/rust/Cargo.lock:1157`): [RUSTSEC-2026-0386](https://rustsec.org/advisories/RUSTSEC-2026-0386), Unix `AsyncFd` I/O safety. Update the mobile lock to an advisory-cleared release, at least 1.53.3 on this line. The root lock already uses 1.54.1. No direct `AsyncFd` use appeared in mobile Rust or remote core. This policy failure does not demonstrate that Remote reaches the affected API.
- **adler 1.0.2** (`apps/mobile/rust/Cargo.lock:15`): [RUSTSEC-2025-0056](https://rustsec.org/advisories/RUSTSEC-2025-0056), unmaintained. It comes through `flutter_rust_bridge → allo-isolate → backtrace → miniz_oxide`. Refresh the parent chain to use the maintained alternative. This is a maintenance finding, not a demonstrated security incident.

Mobile also reported yanked versions of `futures-util`, `pin-project-lite`, `serde`, `serde_core` and `serde_derive`. Review the lockfile diff, rerun the mobile check and adapter tests, and include this manifest in mobile CI. No dependency versions changed during review. Dart, Gradle, CocoaPods and OS packages were outside these two Rust checks.

## Release evidence still needed

Use disposable hosts and test accounts. No production server upgrade or live trust change is needed for these checks.

| Scenario | Evidence to retain |
| --- | --- |
| Default off, enable one route, leave trusted LAN, remove network | Actual bind and discovery state on each platform, time to disconnect, other route unaffected. Check VPN and multiple-interface cases. The LAN selector prefers a qualifying default interface but can select another qualifying physical interface (`crates/scribe-server/src/lan/network.rs:139-172,224-230`). |
| First pair, decline, timeout, re-pair, reconnect | Both devices' displayed identity decisions, no terminal data before admission, no automatic acceptance of a changed saved host, exact desktop version refusal. |
| Two approved clients, both routes, one revoke | Persisted host state, termination of affected connections, fresh approval required, unrelated viewer and PTYs preserved. |
| Take control, Share, reclaim, disconnect, upgrade | Correct input owner, no replay of uncertain input or stale lease, clipboard destination, surviving host sessions, fresh authorization on reconnect. |
| Physical phone, locked or backgrounded | Route selection, protected storage, session teardown, privacy cover, fresh control state. Android and iOS have different capture guarantees. iOS cannot prevent a user taking a still screenshot. |

The PR workspace checks exercise Rust tests. The focused desktop Remote visual scripts run in an informational broader workflow. They use stand-ins and injected events; the LAN dial phase can skip when fixture identity is unavailable. Require the critical pairing and revocation assertions on PRs affecting Remote and record skips separately. A local upgrade test does not establish remote reconnection. The mobile workflow is Android-focused. The two older desktop quickstarts also contain historical account and sharing assumptions; use protocol 14 and the current two modes for acceptance.

Evidence: `.github/workflows/{quality.yml:62-76,e2e.yml:111-170,mobile.yml:30-71}`; `lat.md/test.md:3844-3888,4101-4111`; `tests/e2e/visual/lan-approval.sh:296-308`; `apps/mobile/README.md:107-127,178-219`; `apps/mobile/ios/Runner/PrivacyCover.swift:3-46`; `specs/031-mobile-session-client/spec.md:463-483,508-517`.

## External guidance

- [RFC 6762 §21](https://www.rfc-editor.org/rfc/rfc6762#section-21) describes the cooperative assumptions behind local discovery. [RFC 4251 §4.1](https://www.rfc-editor.org/rfc/rfc4251#section-4.1) describes known host keys and first use. [RFC 9525 §6](https://www.rfc-editor.org/rfc/rfc9525#section-6) separates expected and presented service identities. These are design comparisons, not a claim that Scribe implements SSH or uses Web PKI.
- [Tailscale grants](https://tailscale.com/docs/features/access-control/grants) and [policy examples](https://tailscale.com/docs/reference/examples/grants) explain restricting network reachability separately from application approval.
- [OWASP Authorization](https://cheatsheetseries.owasp.org/cheatsheets/Authorization_Cheat_Sheet.html) covers least privilege and per-request enforcement. [OWASP Logging](https://cheatsheetseries.owasp.org/cheatsheets/Logging_Cheat_Sheet.html) covers correlation, event outcomes and sensitive exclusions.
