# Android-first mobile session client research

Research date: 2026-09-25. Repository baseline: `5381e21`.
Tracking: `scribe-8wnk`, research/design task `scribe-8wnk.1`.
Status: design research, no mobile implementation or device measurements.

## Recommendation

Use Flutter for the Android and eventual iOS interface, a shared Rust client
core for Scribe transport and terminal behavior, and small Kotlin/Swift adapters
for OS services. Use generated Dart/Rust bindings rather than a hand-maintained
FFI. Prove the terminal and native dependency build on both mobile platforms
before committing to a production renderer.

This is a recommendation based on source inspection and platform documentation.
It is not evidence that Scribe's current dependency graph builds on mobile.

## What the repository actually provides

| Area | Evidence at the baseline | Consequence |
| --- | --- | --- |
| Persistent work | `crates/scribe-server/src/session_manager.rs`; live-session registry in `ipc_server.rs` | Phone disconnects can leave the real PTY running on the host. A cold server loss is different from a client disconnect. |
| Session-addressed data | `ClientMessage::AttachSessions`, `KeyInput`, `Resize`; `ServerMessage::SessionReplay`, `PtyOutput` in `crates/scribe-common/src/protocol.rs` | Reuse the data path rather than screen scraping or an SSH wrapper. |
| Window admission | `establish_client_window`, `connection_may_attach`, `filter_attachable_sessions`, `handle_list_sessions` in `ipc_server.rs` | Current remote connections must claim a window. A session-only client needs a distinct authenticated attachment path. |
| Shared geometry | `record_viewport_report`, `apply_authoritative_grid`, `apply_grid_to_window_sessions` | Current smallest-viewport policy resizes every session in a shared window. Mobile viewers must not enter that participant set. |
| Attach ordering | `crates/scribe-server/src/attach_flow.rs`, particularly `attach_one_session` | The existing install-buffer-snapshot-flush ordering is valuable. Reuse its commit boundary, not a separate unsequenced snapshot/read loop. |
| Slow consumers | `OutputSink`, `OutFrame`, `output_queue_drain` in `ipc_server.rs` | Reuse per-connection bounds and replay recovery. The current queue contains `ServerMessage`, so a session-profile encoder needs an explicit seam. |
| Replay representation | `ScreenCell`, `ScreenSnapshot`, `DecPrivateMode` in `screen.rs`; `snapshot_to_ansi` in `screen_replay.rs` | Current replay includes screen/history and ten DEC modes, but these types do not represent all parser state. They lack combining-mark payloads, the Kitty keyboard stack, and a full inactive-screen checkpoint. Do not call them a complete terminal checkpoint. |
| Client terminal | `crates/scribe-client/src/terminal.rs`, `sync_frames.rs` | A display-only Alacritty model already exists, including synchronized updates and independent render snapshots. It is entangled with client navigation modules, not with PTY ownership. |
| Keyboard input | `crates/scribe-client/src/input.rs` | The normalized `KeyInput` and encoder can be extracted from GPUI event conversion. Existing keyboard golden fixtures are reusable. |
| Images | `terminal_image_scene.rs`, `scribe-common/src/terminal_images.rs`, server `terminal_image_sharing.rs` | The host decodes graphics to bounded RGBA and typed placements. Mobile need not implement Kitty/Sixel decoders. It must implement scene composition and capability admission honestly. |
| Memory limits | `ImageLimits::V1` | Desktop ceilings include 128 MiB session CPU image state and 256 MiB projected GPU state. Copying those budgets to a phone is not justified. |
| LAN identity | `scribe-server/src/lan/identity.rs`, `tls.rs`; client `lan_dial.rs` | Reuse Ed25519 identity, SPKI derivation, and TLS signature verification. Separate crypto from desktop keyring/storage. |
| LAN server verification | `NoServerPins` and `LanDialer::connect` in `lan_dial.rs` | The existing desktop dialer discards the observed server identity. Mobile saved hosts should pin the actual server key and require confirmation on change. Do not describe current desktop dialing as persistent server pinning. |
| Release coupling | `REMOTE_PROTOCOL_VERSION = 11` | Existing exact-match desktop negotiation cannot be the mobile release contract. Store rollout timing is independent of desktop updates. |
| Alternate input path | `agent_api/mod.rs` writes directly to the PTY | A session control gate must include authorized agent/CLI writes, not only GUI `KeyInput`. Server-generated terminal replies remain a separate input class. |
| Mobile build dependency | `scribe-client/Cargo.toml` links GPUI and `scribe-server`; `scribe-common` includes Unix socket and launchd modules | Do not link the current client/server crate wholesale into a phone app. Extract portable code and narrow dependency features. |
| Alacritty portability | Locally installed pinned `4c129667` fork's `alacritty_terminal/Cargo.toml` includes Unix PTY and signal dependencies | A display-only consumer does not automatically produce a PTY-free mobile build. Compilation and symbol inspection are early gates. |
| License | Workspace and `scribe-common` declare `GPL-3.0-or-later` | An iOS distribution decision is required before promising App Store delivery of a linked shared core. |

The architecture tools' search/section calls returned no matches in this
session. Relevant `lat.md/server.md`, `protocol.md`, `client.md`,
`architecture.md`, and `test.md` sections were read directly; `lat locate`
resolved them through the CLI. Baseline `lat_check` passed.

## Framework comparison

| Option | Reuse across Android and iOS | Cost for Scribe | Decision |
| --- | --- | --- | --- |
| Flutter plus Rust | Shared UI, input interaction, terminal drawing, connection state, protocol and terminal core | Dart layer, generated FFI, native adapters; terminal canvas must be verified | Recommended. Flutter explicitly supports custom rendering and direct FFI; FRB supports both mobile targets. [S1][S2][S3] |
| Compose Multiplatform plus Rust | Shared Kotlin UI and Rust core | Kotlin/JVM and Kotlin/Native bindings require a deliberate integration route; ordinary UniFFI Kotlin support is not proof of KMP support | Credible second choice. Compose iOS is stable; do not reject it as experimental. Its Rust bridge adds an integration decision we do not need with Flutter. [S4][S5][S6] |
| Kotlin/Compose plus Swift/SwiftUI, Rust through UniFFI | Shared protocol, security, terminal model and input encoder | Two UI/renderer/input integration implementations | Sound fallback if native accessibility/input materially defeats the shared UI. Less UI reuse. Mozilla uses UniFFI for Android and iOS. [S5] |
| React Native plus Rust | Shared UI and core, with native integration | Rust/native binding and custom drawing integration; no existing React Native investment in this repo | Feasible, but no demonstrated Scribe-specific advantage. Official cross-platform native module guidance is C++. [S7] |
| Browser/PWA or WebView-first terminal | Shared web UI and a mature web terminal ecosystem | Browser transport cannot directly reuse the existing raw TCP/mTLS client path; requires native networking bridge or a host WebSocket adapter | Do not add another listener/gateway solely to accommodate this choice. An embedded WebView remains a fallback renderer, not the selected architecture. |
| Port GPUI to mobile | Maximum apparent desktop renderer reuse | Mobile embedding, lifecycle, keyboard, accessibility and packaging become a separate platform project | Reject for this feature. No mobile port has been demonstrated by this investigation. |

No percentage of code sharing is claimed. The proposed boundaries deliberately
share the terminal, protocol, state machine and UI; native credential storage,
network discovery, lifecycle hooks and signing remain platform-specific.

## Terminal renderer decision

### Reuse Scribe's model, replace only the paint backend

The preferred path extracts the existing display-only Rust model, synchronized
frame handling, keyboard encoder, selection, and CPU image scene. Flutter paints
an immutable viewport and provides mobile gestures, text input and semantics.
The phone does not run a shell or create a PTY.

Start with a Flutter canvas/render object, coalesced frame notifications and
bounded bulk snapshots. A widget per terminal cell and an FFI call per character
are both inappropriate. Native GPU textures are an escalation only if measured
canvas performance misses the declared budget; they add GPU lifetime and
platform integration work before there is evidence it is needed.

### Why not immediately choose xterm.dart?

The upstream README advertises mobile support, CJK/emoji, IME and a separate
terminal core. Its MIT license is permissive. The inspected `TerminalView`
constructor takes a concrete Dart `Terminal`, and automatic terminal resizing is
on by default. It is not a ready-made renderer interface for Scribe's Rust grid.
The upstream tree inspected was `d35ba2cc72d0b89b0fd19af69d57df2c02f26a16`;
its manifest reports version 4.0.0. [S8]

It is a useful comparison/spike candidate. Selecting it for production would
introduce a second terminal implementation and still require Scribe-specific
image, replay, scrollback-trim and keyboard-mode work. The inspected evidence
does not establish Scribe image-scene compatibility. Do not infer that an ANSI
terminal widget implements Scribe's typed terminal-image protocol.

### Replay correctness is a separate gate

Even reusing the same terminal engine does not repair missing checkpoint state.
The parity spike must compare server and client before and after attach, including
combined characters, inactive screen restoration, current/saved attributes,
margins, tab stops, pending escape sequences and keyboard modes. Snapshot plus
post-snapshot bytes must describe one consistent boundary.

Reuse the existing replay where it is sufficient. Add a versioned state sidecar
or a fuller checkpoint only for demonstrated gaps. If Alacritty cannot export
required state without an unmaintainable fork, record that as a failed gate and
reconsider the renderer/state-transfer design before shipping input control.
A successful shell-prompt demo is insufficient evidence.

## Mobile platform findings

- Android Doze and App Standby defer background CPU/network access. iOS may
  suspend background scenes. Foreground reconnection and authoritative replay
  are required; an always-live background socket is not the product contract.
  Do not seek battery-optimization exemptions or invent a foreground service
  solely to keep this terminal viewer connected. [S9][S10]
- Current Android documentation states local-network permission enforcement for
  apps targeting Android 17/API 37. Android 16's opt-in mechanism is different.
  Native/Rust sockets are covered too. Manual LAN address entry must handle the
  relevant permission; NSD's system picker can grant narrower service access.
  Version-gate implementation against the actual target SDK. [S11]
- Use Android NSD and Apple Bonjour adapters for `_scribe._tcp.local.` rather
  than assuming a desktop multicast implementation behaves identically on
  phones. iOS needs the local-network purpose string and declared Bonjour
  service type. Permission denial is a distinct UI state. [S12][S13]
- Keep Tailscale in the installed OS client. MagicDNS/IP connectivity is usable
  by ordinary apps. Android app-based split tunneling can exclude Scribe, so
  connection diagnostics must mention it. Do not embed a second VPN or assume
  access to the desktop `tailscaled` LocalAPI on a phone. [S14][S15]
- Android's Keystore can hold a non-exportable wrapping key. This does not imply
  the existing Rust Ed25519 signing key can become non-exportable without a
  platform signer integration. Baseline design wraps the PKCS#8 identity and
  decrypts it into bounded Rust-owned memory while connected. [S16]
- On iOS, a device-only, unlocked Keychain item fits foreground-only credentials.
  It does not migrate to another device. Exclude Android identity material from
  backup and device transfer too; restoring an identity should require pairing
  again. [S17]
- Google Play's 16 KiB page-size requirement applies to native libraries. Check
  the complete APK/AAB, not only the Rust library. Official guidance identifies
  AGP 8.5.1+ and NDK r28+ as the straightforward alignment route when all prebuilt
  dependencies are compatible. Use the actual stable Flutter-supported toolchain
  and inspect produced ELF/package alignment. [S18]
- AWS-LC's current platform table includes Android and Apple mobile targets.
  That is evidence for investigating reuse of Scribe's existing rustls provider,
  not proof that the pinned Scribe versions cross-compile. Avoid changing the
  crypto provider simply to avoid doing that build. [S19]
- Flutter custom painting does not automatically provide useful terminal
  accessibility. Its semantics builder must be supplied, with an accessible
  transcript/selection path and real TalkBack/VoiceOver checks. [S20]
- FRB supports streams and asynchronous Rust. Its stream documentation does not
  establish bounded end-to-end backpressure for this application. Use one
  coalesced invalidation plus a pull of the latest frame; do not forward an
  unbounded stream of cell arrays through Dart. [S2][S3]

## Licensing and distribution

The FSF documents historical conflicts between GPL distribution and App Store
restrictions. That history is a concrete reason to review the current license
and terms, not a legal determination that every GPL app is impossible on iOS.
Apple's current agreements and the actual dependency/contributor inventory must
be reviewed for the intended distribution channel. [S21][S22]

A possible path is an approved dual license or an appropriate exception for code
whose rightsholders can grant one, with a compatible dependency inventory.
Moving files to another crate or adding a different license field does not grant
that authority. Another option is a separately implemented, appropriately
licensed protocol client, which reduces existing-code reuse. No license change
is authorized or performed by this design.

An Android internal APK is the recommended first distribution milestone.
Public-store release is a separate decision. iOS compilation and device testing
can be designed early while distribution clearance remains outstanding.

## Evidence limitations

This phase made no application build, mobile dependency installation, device
connection, latency measurement, or live server change. Flutter, Dart, adb and
sdkmanager were not on this host's PATH; installed Rust targets were
`x86_64-unknown-linux-gnu` and `aarch64-apple-darwin`, not Android/iOS targets.
A Mac with Xcode and real phone access are needed for the iOS proof. Tool
installation must be requested before implementation needs it.

Some raw upstream fetches failed, including the public pinned Alacritty manifest;
the locally cached pinned manifest was inspected instead. Search snippets are
identified below where a full page was not read. Live documentation is not a
release pin; exact SDK, bridge and native dependency versions are frozen during
the portability spike, not guessed here.

## Sources

Sources accessed or returned by search on 2026-09-25. Full fetched bodies were
kept in Quill's transient context store. These links are the durable references.

- [S1] [Flutter architecture](https://docs.flutter.dev/resources/architectural-overview), full Markdown fetched. Shared UI, platform embedders and FFI.
- [S2] [flutter_rust_bridge upstream](https://github.com/fzyzcjy/flutter_rust_bridge), README fetched. Supported platforms, generated types and async integration.
- [S3] [FRB streams](https://cjycode.com/flutter_rust_bridge/guides/types/translatable/stream), upstream Markdown fetched. Stream lifetime and setup behavior.
- [S4] [Compose Multiplatform iOS stable announcement](https://blog.jetbrains.com/kotlin/2025/05/compose-multiplatform-1-8-0-released-compose-multiplatform-for-ios-is-stable-and-production-ready/), official search result; [Google KMP documentation](https://developer.android.com/kotlin/multiplatform), official search result.
- [S5] [UniFFI guide](https://mozilla.github.io/uniffi-rs/latest/), fetched; [Mozilla project](https://github.com/mozilla/uniffi-rs), search result. Kotlin/Swift bindings and Firefox usage.
- [S6] [Gobley KMP bindings](https://crates.io/crates/gobley-uniffi-bindgen/0.1.0), discovery result only. Evidence of a separate KMP binding route, not a selected or validated dependency.
- [S7] [React Native cross-platform C++ modules](https://reactnative.dev/docs/the-new-architecture/pure-cxx-modules), official search result.
- [S8] [xterm.dart](https://github.com/TerminalStudio/xterm.dart), README, manifest, MIT license and [pinned TerminalView](https://github.com/TerminalStudio/xterm.dart/blob/d35ba2cc72d0b89b0fd19af69d57df2c02f26a16/lib/src/terminal_view.dart) fetched.
- [S9] [Android Doze and App Standby](https://developer.android.com/training/monitoring-device-state/doze-standby), official search result.
- [S10] [Apple app lifecycle](https://developer.apple.com/documentation/uikit/managing-your-app-s-life-cycle), full documentation JSON fetched; [Apple networking overview](https://developer.apple.com/library/archive/documentation/NetworkingInternetWeb/Conceptual/NetworkingOverview/Platform-SpecificNetworkingTechnologies/Platform-SpecificNetworkingTechnologies.html), official search result.
- [S11] [Android local-network permission](https://developer.android.com/privacy-and-security/local-network-permission), fetched and enforcement section read.
- [S12] [Android NSD](https://developer.android.com/develop/connectivity/wifi/use-nsd), official search result; [NsdManager](https://developer.android.com/reference/kotlin/android/net/nsd/NsdManager), official search result.
- [S13] [Apple TN3179](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy), full documentation JSON fetched and Bonjour requirements located.
- [S14] [Tailscale device connections](https://tailscale.com/docs/how-to/connect-to-devices) and [MagicDNS](https://tailscale.com/docs/features/magicdns), official search results.
- [S15] [Tailscale Android split tunneling](https://tailscale.com/docs/features/client/android-app-split-tunneling), official search result.
- [S16] [Android Keystore](https://developer.android.com/privacy-and-security/keystore), official search result.
- [S17] [Apple device-only unlocked Keychain](https://developer.apple.com/documentation/security/ksecattraccessiblewhenunlockedthisdeviceonly), official search result.
- [S18] [Android 16 KiB page sizes](https://developer.android.com/guide/practices/page-sizes), fetched; NDK/AGP sections read.
- [S19] [AWS-LC platform support](https://aws.github.io/aws-lc-rs/platform_support.html), fetched.
- [S20] [Flutter CustomPainter](https://api.flutter.dev/flutter/rendering/CustomPainter-class.html) and [semanticsBuilder](https://api.flutter.dev/flutter/rendering/CustomPainter/semanticsBuilder.html), official search results.
- [S21] [FSF App Store GPL enforcement](https://www.fsf.org/news/2010-05-app-store-compliance), historical primary-source search result, not current legal clearance.
- [S22] [Apple App Review Guidelines](https://developer.apple.com/app-store/review/guidelines/), current release-review reference; search returned Apple's published guideline PDF and an archived page. Current agreements still require review before distribution.
