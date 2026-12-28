# Architecture

Scribe is a GPUI terminal client and a session-owning server joined by a frozen
local IPC protocol.

## Design Philosophy

The UI (client) and process manager (server) are separate OS processes connected over a Unix domain socket. Sessions survive client restarts, crashes, and upgrades because the server owns PTY lifetime independently.

## Crate Map

The workspace contains nine crates, each with a focused responsibility.

### scribe-common

Shared desktop types: IPC protocol, errors, configuration, themes and socket paths. Terminal-image wire types are re-exported from `scribe-remote-core`, keeping the portable model independent of desktop configuration.

It also holds the macOS FFI both desktop binaries call: the launchd slot contract in `macos_launchd` and process metadata lookups in `macos_proc`.

The protocol surface also carries the  /  message pair that backs the settings window's release-history panel.

### scribe-remote-core

Portable session wire types, bounded framing, display frames, terminal-image scene and geometry, keyboard encoding, shared LAN TLS verification and the mobile observer client. It owns no PTY, GUI, desktop keyring or platform service.

The server and mobile client share this crate without linking a desktop
application. [[crates/scribe-remote-core/src/framing.rs]] is the four-byte
length plus MessagePack codec with separate request and response ceilings.
[[crates/scribe-remote-core/src/bootstrap.rs]] carries the session-profile offer
inside the existing remote preambles; [[crates/scribe-remote-core/src/session.rs]]
is the bounded request/response enum; [[crates/scribe-remote-core/src/client.rs]]
is the one-request-at-a-time observer that owns its stream per RPC. TLS receives
certificate/key material from its caller; server keyring access remains in
`scribe-server::lan::identity`. Desktop modules re-export the moved
implementations (TLS, image types and scene, keyboard encoder) to preserve
caller paths; the placement geometry and placeholder table are imported from
this crate directly, so the desktop keeps no dead shim for them. The `client` feature pulls
in `rcgen`, `rustls` and Tokio networking; the server uses `tls` and `identity`.
The `identity` feature is [[crates/scribe-remote-core/src/identity.rs#DeviceIdentity]],
the key-and-certificate value the server loads from its keyring and the desktop
client rebuilds from DER its own server hands it. Sharing it here is why
`scribe-client` does not depend on `scribe-server`.
[[crates/scribe-remote-core/src/palette.rs#xterm_rgb]] is the one xterm
256-colour table: the desktop palette is built from it before a theme replaces
the first sixteen, and the phone resolves indexed colours through it.
[[crates/scribe-remote-core/src/fingerprint.rs]] is how a Device ID is shown
to people, as hex and as six read-aloud words from one table, so a computer
names itself in the words a phone shows for it.
[[crates/scribe-remote-core/src/session.rs#AgentState]] fixes the names agent
states travel under in the session list; the server maps its own state to it
explicitly, so renaming a type cannot change what phones in use are sent.

### scribe-pty

Low-level  management: async file descriptor wrappers for zero-copy PTY I/O, OSC sequence interception running in parallel with alacritty_terminal's parser, and metadata extraction (CWD, title, AI state) from terminal output streams.

### scribe-server

Long-running daemon that owns PTY sessions, manages  with auto-naming and durable , coordinates  for zero-downtime upgrades via SCM_RIGHTS fd passing, and handles software . Also backs the  panel via the  and the new  message.

[[server#Remote Control]] accepts connections over Tailscale or a trusted LAN. Both listeners default to off. Both require mutual TLS and approval of the connecting device on the host.

### scribe-client

GPU frontend that renders , handles , manages , renders  from server snapshots, and speaks IPC.

The client owns the [[client#Remote Control#Connect Picker|remote picker]], the shared viewport and the reclaim banner. Its [[client#Remote Control#Reconnect State Machine|remote supervisor]] redials the same peer and assigned window after an interruption without replaying input or requesting takeover.

### Retired renderer

The former standalone renderer is deleted. Its palette, shaping, and
box-drawing responsibilities now live in the GPUI client's terminal paint path.

### Integrated settings

The former `scribe-settings` binary is deleted. `scribe-client --settings`
opens the integrated GPUI window, which writes the same TOML configuration and
uses the same live watcher path.

The settings window also shows a  browser fed over IPC and a  sourced from the build-time workspace version.

Stateful actions that need an immediate server-side response (e.g. the Updates page's "Check Now" button) open a transient `server.sock` connection via  instead of going through the config file.

### scribe-cli

Thin CLI entry point that launches the client process and hosts the one-shot
agent command surface.

Agent calls opt into a progress acknowledgement: the CLI applies its 3-second
compatibility deadline only until the first frame, then waits through the
bounded prompt and action-completion budgets for the terminal response.

### scribe-hook-helper

Tiny binary invoked by AI-tool hook adapter scripts and shell-integration scripts to emit one  to the server and exit 0.

Reads `SCRIBE_HOOK_SOCK` and `SCRIBE_SESSION_ID` from env (both injected by Scribe into every PTY it spawns); no-ops silently when either is unset. After writing its frame it waits for the server's EOF inside the existing 100 ms total budget, keeping the Unix connection alive while macOS verifies the sender with `getpeereid`; exiting immediately after the write raced that check into `ENOTCONN` and dropped otherwise complete events. Argv carries only fixed selectors (`--provider`, `--event`, `--state`, `--fill-percent`, `--conversation-id`, `--baseline-ready`); every value-bearing field arrives as a JSON document on stdin under `--payload-stdin`. The per-provider adapters in `dist/ai-hook-*.sh` translate AI tool hook stdin JSON into that document, and the shell-integration scripts stream `{"added": …, "removed": …}` the same way to feed `HookEventKind::EnvChanged` into the same channel. `/proc/<pid>/cmdline` is world-readable and one argument cannot exceed `MAX_ARG_STRLEN` (128 KiB), so the previous argv form both exposed prompts and exported secrets to every local account and silently lost oversized payloads to `E2BIG` — with the caller ignoring the exit status, the event simply vanished. A field the document omits still falls back to its old `--flag`, which is what keeps shells that were running across the upgrade working until they restart. Accepted `--event` tokens are the clap `snake_case` renames of `EventKind`, and a mis-spelled one is dropped at `Cli::try_parse` with a silent exit 0 (FR-007) — no socket is ever opened — so a unit test scans every literal `--event=` and `--provider=` value under `dist/` and fails when a shipped script passes a token the helper would reject. See  for the full pipeline and `specs/003-ai-hook-channel/` for the design docs.

### scribe-test

Integration test harness with PTY capture, IPC helpers, and assertion utilities.

## Mobile Session Client

The phone client is one Flutter app for Android and iPhone over portable Rust logic. Session access is independent of desktop window ownership and runs over the existing authenticated LAN and Tailscale listeners.

The server side is [[crates/scribe-server/src/ipc_server/session_access.rs]]
(catalog, attach, bounded frame pull, pixel pull, detach),
[[crates/scribe-server/src/ipc_server/session_layout.rs]] (window layout and
screen previews for the picker),
[[crates/scribe-server/src/ipc_server/session_project.rs]] (the CI runs and
issue board of an open session's project, read-only) and
[[crates/scribe-server/src/ipc_server/mobile_control.rs]] (claims, requests,
input, resize, desktop decisions), all reached only after transport
authorization and never through the window dispatcher.
[[crates/scribe-server/src/session_control.rs]] holds each session's input
lease, generation, pending request and geometry override;
[[crates/scribe-server/src/session_frame.rs]] captures authoritative display
frames from the real Term. `apps/mobile/` is the Flutter application:
`apps/mobile/rust/src/api/simple.rs` is the generated-binding boundary that owns
connections, frame deduplication and the bounded pixel cache;
`apps/mobile/lib/connection.dart` owns hosts, sessions, control and input flow
behind its screens; `apps/mobile/lib/terminal_view.dart` paints frames and
decoded images and handles terminal touch;
`apps/mobile/lib/storage.dart` persists hosts and device identity through
the phone itself, asked through one generated interface that Android's
`MainActivity.kt` and the iPhone's `Device.swift` each implement
([[client#Client#Mobile Session Client#Phone interface]]). See
[[client#Mobile Session Client]], [[server#Mobile Session Observation]] and
[[protocol#Mobile Display Frames]].

Verified on an isolated emulator: observation, explicit free-claim and
request-and-grant control, IME-gated input, classic and placeholder images,
fit-to-phone geometry with desktop restore, and a 100-reconnect soak. The
iPhone app is built and tested by hand on a Mac's simulators, not in CI; it
has not run on a real iPhone, is not signed, and has no App Store Connect
record. Those, physical-device validation and release memory measurement
remain open under Beads epic `scribe-8wnk`.

`apps/mobile/rust/rust-toolchain.toml` lists every target the app's library
is built for, the machines that run its widget tests included: the build
hook refuses a host it does not list, which is why an Apple Silicon Mac is
there beside Linux.

Two things in the iPhone project are there for the App Store and the first
second of a launch. `Info.plist` declares `ITSAppUsesNonExemptEncryption`
false, the developer's statement that the app's only encryption is standard
TLS, so an upload is not held for that question. Both storyboards are the
app's ground colour, so a launch does not flash white before Flutter draws.
The app icon is the `>_` art of `dist/scribe-icon-512.png` on `#101216`,
the ground of Android's launcher icon, opaque and square in every size of
`AppIcon.appiconset` as the App Store requires.

The phone app and `scribe-remote-core` carry an additional permission under
GPLv3 section 7, `LICENSE-APP-STORE-EXCEPTION`, because an app store's terms
forbid what the GPL requires a distributor to allow. It covers only
`apps/mobile/` and `crates/scribe-remote-core/`, so the app must link no
other Scribe crate without that crate being brought under it first.
`CONTRIBUTING.md` keeps it valid as contributions arrive.

`specs/031-mobile-session-client/spec.md` defines scope, extraction boundaries,
mobile lifecycle, input control, geometry and verification gates.
`specs/031-mobile-session-client/contract.md` proposes a separately versioned
session profile over the existing authenticated LAN and Tailscale listeners.
`specs/031-mobile-session-client/research.md` records repository evidence,
platform sources, alternatives and unresolved portability/licensing gates.
Implementation and dependencies are tracked under Beads epic `scribe-8wnk`.

The isolated `tools/mobile-client-spike/core/` probe consumes the pinned desktop
Alacritty engine and production replay encoding, links the shared image scene
from `scribe-remote-core` directly, and source-includes only the desktop
palette, without linking GPUI or the server. `tools/mobile-client-spike/app/` paints its fixed-grid
fixtures in Flutter through generated Rust bindings and stages native IME text
until explicit commit. It tests mobile feasibility, not remote connectivity.

The native-assets build hook respects Flutter's declared Android minimum instead
of the helper dependency's hardcoded API 35. The artifact checker verifies 16 KiB
APK/ELF alignment and absence of PTY/process-spawn dynamic imports in the bridge.
For an iPhone the same hook passes cargo the oldest iOS the app supports:
nothing else does, hooks do not see Xcode's environment, and without it Rust
builds for its own floor while the TLS library's C builds for the newest
SDK, and the two do not link.

## Maintainability Audit

`specs/032-maintainability-audit/audit.md` records the December 2026 audit: 160 verified findings, what changed for each, the decisions left to the owner and what still has to be checked by hand.

`specs/032-maintainability-audit/findings/README.md` lists every finding with its outcome. The scope files beside it hold the evidence as written against base commit `872925f5`, so their line numbers do not match the current tree.

## Build Tooling

Scripts and helpers used during local development builds.

### lat.md Agent Tooling

Agent-facing lat.md discovery and validation are host-owned, not part of Scribe's runtime or source tree.

The repository keeps architecture and test intent under `lat.md/`, while the
active agent host provides `lat_search`, `lat_section`, `lat_locate`,
`lat_expand`, `lat_refs`, and `lat_check`. The host also owns the lifecycle
policy that reminds agents to search before work and validates references and
documentation sync when work ends.

Scribe does not register a second project-local Pi extension under
`.pi/extensions/`. Keeping one registration owner prevents duplicate tool
names and competing lifecycle hooks when the host already supplies the same
surface.

This boundary also keeps Pi extension APIs, TypeBox schemas, TUI renderers, and
their package versions outside the application repository. Removing the local
extension changes where agent commands are registered; it does not change the
`lat.md/` format or the requirement to keep those documents synchronized with
Scribe behavior.

### Rust Toolchain and CI Images

Scribe pins Rust 1.95 for local builds, release CI, and the functional and visual test images so GPUI builds use one supported compiler and native dependency set.

`dist/ci/install-tool.sh` verifies pinned SHA-256 digests before extracting `just`, `cargo-deb`, Minisign, `cargo-deny`, `cargo-machete` or gitleaks into a runner-local directory. All but `cargo-deb` come from their upstream releases; `cargo-quickinstall` supplies `cargo-deb` for both Linux architectures. The last three are pinned for x86-64 Linux only, the one runner the Quality `hygiene` job and `advisories.yml` use; gitleaks is the same release as the pre-commit hook.

The Docker test images install GPUI's font, TLS, Vulkan, Wayland, X11/XKB,
zstd, and Clang prerequisites. The visual image also selects lavapipe's
software Vulkan ICD, keeping rendering tests usable on CI runners without a
hardware Vulkan driver.

### Restart Recipes

`just restart-server` and `just restart-server-release` invoke the server binary directly with `--upgrade` to trigger a zero-downtime hot-reload of the running server without rebuilding.

### Restart Approval Policy

Manual server restarts during active work require explicit user approval because even zero-downtime handoff attempts can still disrupt in-flight tasks and connected clients.

### Release Script

The shared `release.sh` wrapper keeps release-note generation noninteractive so terminal probes cannot pollute confirmation prompts.

`tools/release-me/release.sh` invokes Codex with CI/no-colour terminal environment and, when `setsid` is available, runs the background `codex exec` in a fresh session without a controlling terminal. This prevents Codex's `/dev/tty` colour and cursor probes from being answered into the parent script's later `read -rp` prompts.

The release matrix builds the GPUI client on Apple Silicon and Intel macOS
runners. Each macOS job stages the GPUI executable with its server and
helpers, signs the app bundle, creates its DMG once, submits it for
notarization, staples the accepted ticket, then minisigns the release
artifact. Both macOS jobs verify the pinned SHA-256 of the upstream universal
Minisign archive before extraction, avoiding Homebrew source builds on Intel.
Linux `.deb` releases continue through the same artifact and publish path.

Release CI disables `Swatinem/rust-cache` caching for `~/.cargo/bin` and uses a cache prefix that excludes older bin-cached archives. This prevents restored caches from replacing the runner's `cargo` shim with unrelated binaries before the release build starts.

### macOS App Icon

The Mac app's icon is an Icon Composer document compiled ahead of time: the `>_` art on its dark ground, which macOS masks to its own rounded square. Every macOS from 13 shows that one icon.

macOS 26 shrinks an icon that is not its own shape onto a gray tile, and the art alone, which the Linux package and the README use, is not. So
`dist/macos/icon.json` sets the art from `dist/scribe-icon-512.png` on a solid
fill with glass off, and `dist/macos/compile-icon.sh` has `actool` turn it
into `Assets.car`, which `Info.plist` names in `CFBundleIconName`. Systems
before 26 draw the bitmaps `actool` puts in the same catalog; no switch keeps
them out, so an icns of the bare art beside it would never be shown.
`Scribe.icns` is therefore `actool`'s own rendering, kept for whatever reads
`CFBundleIconFile`, and it stops at 256 pixels.

Both compiled files are checked in and `dist/macos/build-dmg.sh` only copies
them. `actool` reads this format from Xcode 26 on, the release builds on macOS
15 hosts where that version is reported to crash now and then, and the icon
changes rarely. Nothing checks that the catalog matches its sources, so the
script has to be rerun on a Mac whenever either changes.

### Mobile Release

Every release carries the Android app as `scribe-mobile.apk` beside a manifest, `scribe-mobile.json`, both under fixed names so `releases/latest/download/` reaches them.

`release.yml`'s `mobile` job supplies both and the publish job waits for it: a
release without them would break the link the settings window's QR code
carries ([[settings#GPUI Settings Window#Phone app download]]) and the address
installed apps look for updates at
([[client#Client#Mobile Session Client#Self-update]]). The names have no
version in them because GitHub's latest redirect matches assets by exact name.

The app is built from the tag on every release, as the desktop artifacts are,
so its version is always the release's and each higher version carries a
higher version code: phones are offered every release, a desktop-only one
included, as the desktop is offered a phone-only one. An
earlier scheme carried the previous release's APK forward when a hand-kept
list of its sources had not changed. It saved a six-minute job that runs
beside far longer ones, and a source missing from the list would have shipped
a stale app that no phone was ever told to replace.

`dist/ci/build-android-apk.sh` builds an arm64 release APK and derives
Android's version code from the version itself (1.2.3 is 1002003), since
Android refuses to install over a higher code; a pre-release suffix keeps its
version's code, and a version the scheme cannot hold is refused before
building. Two checks then stand between the build and
`target/scribe-mobile.apk`, which is written with its manifest only if both
pass.

The signer check reads every signer back with `apksigner` and requires the
release certificate's SHA-256 alone. It reads only the digests, because the
label before them changed between build-tools 36 and 37, and it fails outright
when it can read none, so the pull-request build catches the next such change
rather than the release. It exists because
`apps/mobile/android/app/build.gradle.kts` signs a release build with the
debug key when `SCRIBE_ANDROID_KEYSTORE` is unset, which keeps development
builds working and would otherwise publish an APK no later release could
update.

The page-size check requires every native library in the APK to be laid out
for 16 KB pages, which newer phones need to load it at all. NDK 28 does that
by default and older ones do not, and Flutter hands the Rust build whichever
NDK `ANDROID_NDK_HOME` names ahead of the one Gradle uses. GitHub's runners
set that variable to an older NDK, so `.github/actions/mobile-toolchain`
installs the NDK this Flutter builds with and points the variable at it; the
check catches the same drift anywhere else. Mobile CI and release jobs use
`setup-java` to cache the Gradle wrapper and dependencies. The Gradle build
files, wrapper properties and Flutter lockfile key the dependency cache.

The key reaches Gradle only by environment: `SCRIBE_ANDROID_KEYSTORE` (a
PKCS12 store, alias `scribe-mobile`) and `SCRIBE_ANDROID_KEYSTORE_PASSWORD`.
CI decodes the `ANDROID_KEYSTORE_BASE64` secret to a temporary file that a
trap removes however the step ends. Because the key cannot be revoked, the job
has a read-only token and the toolchain action pins its third-party actions to
commits. The APK is minisigned like the other artifacts. Losing the key means
no installed copy can be updated, only replaced.

`.github/workflows/mobile.yml` is the check between releases. On a pull
request or a push to `main` that touches the same inputs it analyzes the app,
runs its tests and runs the build script with `SCRIBE_ANDROID_DEV_BUILD=1`:
the same build and page-size check without the key, the signer check or any
output. Without it the app would first be built at tag time, where a failure
stops the desktop release too. It also regenerates both of the app's
committed generators' output, the phone interface and the bridge to the app's
Rust side, and fails if either differs from what is committed. A stale bridge
compiles: its encoders end in `unimplemented!` and write fields one by one, so
it panics or leaves a field out the first time a phone is sent what it lacks.
The bridge's generator is built from source at a pinned version with the
`cargo-expand` it calls, and the two binaries are cached under a key naming
both versions; left alone the generator installs the newest `cargo-expand`,
which needs a newer Rust than the app's.

The app's Rust side is its own Cargo workspace, which the repository's
format, lint and test runs never reach, so the same job runs `cargo fmt
--check`, `cargo clippy -D warnings` and the tests on it. Its lint table in
`apps/mobile/rust/Cargo.toml` is the workspace's panic-preventing subset
(`unwrap_used`, `expect_used`, `panic`, `indexing_slicing`, `todo`,
`unimplemented`), and the root `clippy.toml` applies to it as to any crate
below it. The generated `frb_generated.rs` is exempt from both tools on its
`mod` line in `apps/mobile/rust/src/lib.rs`, because the generator formats it
its own way and unwraps freely.

No workflow builds the iPhone app. That needs a Mac, a job that compiled it
and ran its simulator tests took half an hour of one on every change to the
phone app, and no release ships an iPhone build for it to protect. It is
built and tested by hand on a Mac, with the same scripts the job ran
([[test#Mobile Phone Interface]]); a job belongs back here when a release
does ship one.

### Lint Suppression Guard

New Rust lint suppressions are blocked by a committed baseline so contributors must fix the underlying warning instead of adding `#[allow]` or `#[expect]`.

`tools/check-no-new-lint-suppressions.sh` scans the staged, working, or CI target tree and compares the discovered suppression inventory against `tools/lint-suppressions-allowlist.txt`. That keeps the repo's narrowly scoped unavoidable suppressions explicit while rejecting any drift. The guard runs in pre-commit, `just lint-suppressions`, and the normal pull-request quality workflow. `third_party/` is pruned from the scan so vendored upstream suppressions do not need allowlist entries. The two `flutter_rust_bridge` generated binding files under `apps/mobile/` and the spike are allowlisted by their canonical header because codegen rewrites that header on every run; the allowlist key is the whitespace-stripped attribute, not the displayed text. The app's `lib.rs` carries one more entry, on the `mod` line of that generated file, for the lints its own crate's table and the root `clippy.toml` add.

In `--working-tree` mode, `git worktree list --porcelain` resolves every other linked worktree of the repo (such as an implement-ready task checkout under `.worktrees/`) and prunes those paths from the walk, since a sibling worktree's own tracked source is not part of this working tree's suppression inventory. Staged and range scans already exclude other worktrees because `git checkout-index` and `git archive` only ever materialize tracked content for the target ref, so this pruning is `--working-tree`-only. `tools/check-no-new-lint-suppressions-tests.sh` (run via `just lint-suppressions-tests`, and by the Quality workflow's lint-suppression job) is the regression coverage: it builds an isolated fixture repo with a nested linked worktree to prove that worktree's suppressions are ignored while a real new suppression in tracked source is still rejected.

### Reachability Gate

A feature that compiles and passes unit tests but is never constructed by the running binary must not hide behind a green test run. rustc gates inbound messages and layout actions; a small script gates library modules.

The 016 reachability audit (`specs/016-gpui-client-rebuild/reachability-audit.md`) found the crate shipping far more implemented surface than `main.rs` could reach: most library modules were never imported, most `ServerMessage` variants fell into a `_ => {}` arm, and most `LayoutAction` variants fell into a `_ => tracing::debug!` arm. Both catch-alls are gone, which is what makes the compiler the gate. `handle_layout_action` matches every `LayoutAction` with no wildcard. The reader, [[crates/scribe-client/src/main.rs#dispatch_server_message]], has no wildcard either: its last arm names the variants a window deliberately drops (replies to the settings window's and the CLI's own connections) and hands them to `unhandled_server_message`, which increments a process counter and logs the variant at `warn`. `server_message_variant` supplies that name from another exhaustive match. Adding a protocol variant is therefore a compile error until someone routes it or adds it to the named arm.

`tools/check-reachability.sh` covers the part rustc cannot see: a `pub mod` in the client's `lib.rs` is never dead code to the compiler. The script walks the binary's transitive import closure, prints `reachability: N/M modules wired`, and fails on any module outside it unless `tools/reachability-baseline.txt` lists it as `unwired-module <name>`; it also fails when a listed module has become reachable, and on any other kind of line in that file. Following library-to-library imports keeps live helpers such as `palette` from appearing dead merely because `main.rs` reaches them through `color`. The baseline has no entries today. The check runs in pre-commit (`reachability-baseline`), in `just reachability` (part of `just ready`), and in the pull-request quality workflow.

The script used to recount `ServerMessage` and `LayoutAction` variants too and compare six hand-typed `counts` lines. Those parts were retired after the dispatchers lost their wildcards: every protocol change had to re-type numbers the compiler already enforced, and parallel branches conflicted on those lines.

### GPUI Chrome Accessibility

The GPUI chrome accessibility audit records the custom titlebar, status chrome,
and settings accessibility blockers and their remediation beads.

`specs/016-gpui-client-rebuild/accessibility-audit.md` separates keyboard
operation from AccessKit semantics:
and  currently
track only root focus while their click targets lack roles, names, and state.
The audit assigns five defects to `scribe-38e.108` through `scribe-38e.112`;
closure requires keyboard-only and real screen-reader verification, plus a
debug accessibility-tree check for stable unique nodes.

The AI prompt strip and window status bar each expose one stable AccessKit
status node with a concise state label, leaving decorative spans anonymous.
Transient pane connection and error feedback is log-only: neither the band nor
its status node carries it. An actionable update label is a focusable button that accepts
pointer, Enter/Space, and AccessKit Click activation through the same dialog.

### Parity Inventory Gate

Retired. `specs/016-gpui-client-rebuild/parity-inventory.md` scored the 016 launch gate, which reached GO on 2026-07-28; it is now a frozen record and nothing checks it.

While the GPUI client was being rebuilt, the inventory gave every protocol message, keybinding, rendering behaviour and spec requirement a row whose "Reachable from" cell either named a live-path symbol or carried an em-dash `— (unwired …)` / `— (missing …)` marker. `tools/check-parity-inventory.sh` recounted the tables, checked every typed total against them, required the message and keybinding tables to enumerate the source exactly, and required every requirement id in `spec.md`'s register to be carried by a row. That last rule closed the hole behind the 2026-07-27 NO-GO, when nine requirements had never been enumerated and so were scored by no oracle. `just parity-gate` scored the go threshold: every user-facing row reachable.

The check, both recipes, the pre-commit hook and the CI step were removed once the gate had passed and the legacy client was gone. By then each new protocol variant cost up to a dozen hand-edited totals, the reachable/unwired marker itself was typed by hand and had gone stale (the gate reported NO-GO for rows that were wired), and nothing compared a marker with the source. What still needs guarding is guarded elsewhere: an unrouted `ServerMessage` or unhandled `LayoutAction` does not compile, and an unimported library module fails [[architecture#Build Tooling#Reachability Gate]].

### Vendored Third-Party Dependencies

The `third_party/` directory holds vendored copies of external crates that Scribe cannot consume as published, for two distinct reasons: an outstanding upstream bug, or a trust boundary that requires a reduced attack surface.

The directory is excluded from the workspace (`exclude = ["third_party/*"]`) so workspace lints do not apply to vendored code. Each entry carries its own `README.md` recording the upstream package, VCS revision, crates.io checksum, license files, fork delta, and named security ownership, plus a `DEPENDENCY-TREE.txt` pinning its transitive set. The attribution for every entry also appears in the repository `NOTICE`.

Bug workaround, wired in via `[patch.crates-io]` in the root `Cargo.toml`:

- `third_party/unix-ancillary/` — local fork of `unix-ancillary 0.1.0`. Upstream 0.1.0 fails to compile on Apple targets because `ancillary.rs::set_cloexec` references `io::Result`/`io::Error` without importing `std::io`. The fork adds a cfg-gated `use std::io;` that mirrors the function's own cfg. Remove once a fixed release ships on crates.io.

Trust-boundary forks, consumed as path dependencies rather than patches because their public API is deliberately not the upstream one. Both decode untrusted PTY bytes, forbid `unsafe`, drop every encoder and indirect-resource path, and take caller-owned limits, budgets, deadlines, and cancellation hooks. Replacing either with its stock crate, a C decoder, or a generic image library requires a new trust-boundary review — see [[terminal-images#Bounded Sixel Decoder]] and [[terminal-images#Bounded Kitty PNG Decoder]]:

- `third_party/icy-sixel-decoder/` — decoder-only fork of `icy_sixel 0.5.0`, MIT OR Apache-2.0, consumed by `scribe-server`.
- `third_party/image-png-decoder/` — decoder-only fork of `png 0.18.1` published locally as `scribe-png-decoder`, MIT OR Apache-2.0, consumed by `scribe-common`.

Feature fork, wired in via `[patch."https://github.com/zed-industries/zed.git"]`:

- `third_party/gpui-retained/` — upstream `gpui` and `gpui_wgpu` at the pinned Zed revision plus the Linux retained terminal-base path ([[rendering#Rendering]]). It has no `DEPENDENCY-TREE.txt`; instead `UPSTREAM` records the revision, `scribe-retained.patch` is the complete difference from upstream, `REBASING.md` is the procedure for moving the pin, and `tools/check-gpui-fork.sh` fails when the tree is not upstream plus that patch.

Scribe maintainers own CVE and RustSec review, upstream-diff review, and emergency patches for both decoder forks. Each upstream release and each regular dependency advisory audit triggers a diff against the pinned revision; audited decoder security fixes are ported, the adversarial Docker corpus, `cargo deny`, and the dependency tree are rerun, and the pin, checksum, fork delta, and licenses are updated together. Report a suspected vulnerability privately through a GitHub security advisory on this repository rather than a public issue.

`deny.toml` fails the pre-commit hook on any unignored RustSec advisory, so a fixable advisory is cleared by a patch bump of the named crate in `Cargo.lock` rather than an ignore. Each ignore entry names an owner, a review date, and the upstream change that retires it; the pinned GPUI revision owns the longest-lived set (zbus 5 family, rustybuzz, ttf-parser) because those move only when the GPUI pin does.

### Package Install Flow

`just install` builds and installs the stable `scribe` package, while `just install-dev` builds and installs an isolated `scribe-dev` package with renamed binaries, service unit, and share directory.

The Debian maintainer scripts branch on the package name so `scribe` manages `/run/user/{uid}/scribe`, `scribe-server`, and `/usr/share/scribe`, while `scribe-dev` manages `/run/user/{uid}/scribe-dev`, `scribe-dev-server`, and `/usr/share/scribe-dev`. Each package ships `scribe-hook-helper`, Claude/Codex hook adapters, their setup scripts, and shell integration files in that share directory so `postinst` can seed supported AI hooks without missing-source failures. When installs run through a privileged helper, the scripts derive the desktop user from `SUDO_UID` or `PKEXEC_UID`, which keeps updater-driven `pkexec dpkg -i` installs targeting the real user session instead of root's `/run/user/0`. All `pgrep`/`pkill` calls in maintainer scripts use `-f` (full cmdline match against the absolute binary path) instead of `-x` (match against the kernel comm field), because Linux truncates comm to 15 characters (`TASK_COMM_LEN`) and dev-flavor binary names like `scribe-dev-server` (17 chars) and `scribe-dev-settings` (19 chars) exceed that limit. For client/settings PID capture, `preinst` seeds candidates with `pgrep -f` and then filters by `/proc/{pid}/exe`, because `/usr/bin/scribe-dev` is a prefix of the dev server and settings binary paths. The `preinst` captures PIDs of the active flavor before install, and the `postinst` compares the running binaries (`/proc/PID/exe`) against the installed copies so only changed binaries are restarted after a successful hot-reload. Before any relaunch, `postinst` also migrates legacy prompt-bar color overrides in the flavor-specific `config.toml`: `prompt_bar_bg` is rewritten to `prompt_bar_second_row_bg`, and when an old `prompt_bar_first_row_bg` override is present the script remaps both saved colors through the old mixed-fill formulas so the new exact-fill prompt bar preserves the user's previous appearance instead of jumping to a harsher direct row fill. That migration (first shipped in v0.0.6) and the retired workspace-notes cleanup (first shipped in v0.1.4) are the two one-shot migrations `postinst` still carries; each states its removal condition, and what removing it takes, in a comment header beside the code. Linux server restart decisions also compare a persisted `server-runtime-generation` stamp under `/run/user/{uid}/{app}/`; the stamp is now an opaque hash of launch-critical `postinst` behavior plus the installed user service unit, so changes to runtime environment inheritance or restart flow force a hot-reload even when `/usr/bin/scribe-server` is byte-identical. Once a successor has committed the handoff (see [[server#Server#Handoff#Installer status file]]), `postinst` intentionally stops a systemd-owned predecessor under the service's `KillMode=process` contract, then waits on the captured PID/start-time identities and escalates from TERM to KILL if an older detached server remains wedged after logging shutdown. The successor and handed-off PTY children are outside those exact identities, so cleanup cannot turn a successful handoff into session loss. Linux hot-reload and client relaunches preserve the active GUI session variables (`DISPLAY`, `WAYLAND_DISPLAY`, `XDG_SESSION_TYPE`, `XDG_RUNTIME_DIR`, `DBUS_SESSION_BUS_ADDRESS`, `XAUTHORITY`) so the replacement server keeps clipboard and display access for child PTY sessions. `postinst` now prefers `systemctl --user show-environment` values for those variables and only falls back to the invoking shell when the user manager does not provide them. The server still uses  for zero-downtime hot-reload; client and settings are normally relaunched only when their binary changed. Everything under `/run/user/{uid}/{app}` belongs to the user while `postinst` runs as root, so root never creates, truncates, chmods or chowns anything there: `ensure_state_dir`, `write_user_state_file` (the runtime-generation stamp and the restart-required flag) and the `upgrade.log` truncation all run as the user and replace whatever is at the name instead of following it, root reads those files only while they are plain files, and the prompt-bar migration is handed to a shell running as the user (`migrate_prompt_bar_config_as_user`). A state directory that is a symlink or someone else's makes `configure` leave the running server alone. With `ln -sf /etc/shadow upgrade.log` the old script truncated the target and chowned it to the user. `preinst` follows the same rule: it creates the state directory and writes the client PID list as the user. The copy of the old client it keeps for the Vulkan guard is different, because root later installs that copy over `/usr/bin`: it lives in `/run/{app}-upgrade/client-binary`, root-owned and mode 0700, and `postinst` restores it only when both the directory and the file are plain and owned by the uid running the script. It used to sit in the user's state directory, owned by the user, where any process of theirs could replace it before root installed it. The PIDs `preinst` recorded sit in the user's own runtime directory, so `postinst` treats them as data: `read_recorded_client_pids` keeps only short runs of digits from the first line of a regular file, `select_client_pids` signals a PID only if `/proc` shows a process of the upgrading user running this package's client, and `signal_client_pids` sends the signal as that user rather than as root. A list rewritten to `-1` used to make root run `kill -9 -1`. Client relaunches now wait up to ten seconds, one shared window, for every recorded client PID to exit after SIGTERM, escalate to SIGKILL when needed, and skip relaunch if an old client survives so a fresh replacement client cannot cold-restore a duplicate window before the server clears the old connection. The shared `wait_for_pid_exit` helper in `dist/debian/postinst` treats a PID in zombie (`Z`) state as exited (via `pid_is_zombie`, which reads `/proc/$pid/status`), because a zombie's task is already gone and SIGTERM/SIGKILL are silently dropped — without that check, an unreaped client (e.g. gnome-shell taking its time to `waitpid()` after `ServerDisconnected` exit) would falsely look "still alive" to `kill -0` and block the post-upgrade relaunch indefinitely. See  and .

Every Debian configure checks for executable `bd` without running it. Lookup uses the target user manager's absolute PATH entries, that user's standard local, mise, Go, and Cargo tool directories, Linuxbrew, and system bin directories; absence only warns that the Beads board remains hidden and never fails install or changes the server runtime generation.

If Linux hot-reload fails because the handoff state version changed, `postinst` normally falls back to a true cold restart: it reloads the matching user unit, stops it, kills any detached flavor-specific server processes still holding the lock/socket, clears stale sockets, resets the failed unit state, and then starts the new server. The installer shows only a high-level warning, and it asks the user to save work only when the original server PID is still alive after the failed handoff attempt. Auto-update installs now set a runtime defer marker first, so that same failure path can leave the old server running, persist an `update-restart-required` flag, and skip client relaunches until the UI explicitly approves the cold restart. Once approved, the client starts a detached helper and asks every window to save and exit; the helper waits for those processes, cold-restarts the server, and launches one fresh client for the existing cold-restore fan-out. If a non-deferred cold restart fails, the package script skips client relaunches instead of piling new processes onto a broken server.

Every Debian configure also retries the retired workspace-annotation migration. The script accepts only the exact `scribe` or `scribe-dev` package identity, resolves that target user's XDG state root, and deletes only the matching flavor's legacy TOML artifact plus atomic-write temp siblings as the target UID. It never removes the flavor directory or sibling state. A cleanup-only, fail-closed `/proc` scan captures every exact server PID, process start time, and executable hash without changing the normal socket/`pgrep` lifecycle. Zero captured writers or writers already hashing to the installed binary authorize cleanup independently of service-start success. Older writers require successful hot/cold replacement and verified exit. An immediate rescan must then find no exact server or only installed-binary hashes. Unknown desktop UID, unreadable procfs, deferred/failed replacement of an older writer, exit timeout, unsafe symlinked flavor directory, unresolved state root, deletion error, or failed absence check leaves cleanup pending and emits a retry warning. An explicit migration revision participates in `server-runtime-generation`, forcing the first migration-bearing package through replacement even when the server binary is otherwise unchanged. No backup is created.

Auto-update package downloads are staged under the user runtime directory and Linux passes a verified, unlinked package fd to `pkexec dpkg`, so maintainer scripts install the same inode that minisign verified rather than reopening a mutable temp path.

Settings relaunches also wait for the old singleton to release its lock and socket, then escalate to SIGKILL before starting the replacement if the old process refuses to exit. `scribe-dev` additionally skips automatic Claude/Codex hook setup during install so the stable install's global hook configuration remains untouched.

Before dpkg unpacks the replacement, `preinst` clears the previous backup and
copies the current client to a temporary file in the root-owned stash. Only a
successful copy and permission change publish the backup by rename. On purge,
`postrm` removes that flavor's backup and temporary copies and removes the empty
stash directory, skipping symlinks and directories not owned by the installer.
`postinst` runs `scribe-client --vulkan-probe`; failure restores a complete
backup by the same copy-and-rename sequence if available, warns the user,
and skips relaunch without disturbing
server-owned sessions. The standalone settings desktop entry and its
maintainer-script relaunch path are retired; `scribe-client --settings` is the
supported entry point. Users can roll back other Debian upgrade failures with
`apt install scribe=<previous-version>` and pin that version until fixed.

## Data Flow

Terminal I/O flows through a well-defined pipeline from shell process to screen pixel.

### Write Path

User keystrokes travel from the client through IPC to the server, which writes them to the PTY master fd. The shell reads from the PTY slave and processes the input.

Keyboard-originated input is marked so the server can clear persisted attention states before the next reconnect or handoff snapshot.

With session controls negotiated, [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#atomic_paste]] sends up to 4 MiB in one `PasteInput`. The server checks the generation and owns the bracketed-paste transaction. Older hosts receive `KeyInput` chunks of at most 4 KiB. [[server#Sessions#Input lanes]] keep keys, pastes and focus reports ordered per session so one blocked PTY does not stop other panes.

### Read Path

[[crates/scribe-server/src/ipc_server.rs#process_pty_chunk]] forwards filtered PTY bytes to each attached sink before committing them to the server's terminal. A commit cursor lets [[server#Remote Control#Flow Control]] reconcile concurrent output with a replacement snapshot.

The [[client#GPUI Client Spike#IPC Bridge#Bounded inbound queue]] feeds one ordered parser batch at a time on the blocking pool. Paint and key encoding use the last complete pane projection while a new batch runs.

OSC 52 clipboard reads and writes branch off this path through alacritty_terminal's `Event::ClipboardStore` / `Event::ClipboardLoad` callbacks and travel through the server-side policy engine plus a client round-trip to the host clipboard bridge. See  for the policy decision and the new  /  IPC pair.

### Reconnect Path

On reconnect the client reconciles the session inventory and reattaches retained panes. The server sends a compressed [[common#Session Replay]] for each successful attach and a separate image scene for capable viewers.

Active AI state is restored from the `SessionList` response before `AttachSessions` so the  tracker is populated immediately. The same response also carries an AI provider hint for sessions whose visible attention state was already dismissed, so reconnect preserves provider-aware behavior without reviving the indicator. The per-session `AiStateChanged` messages from `send_stored_metadata` arrive later as an idempotent overwrite.

Sessions that were active during a  retain their pre-handoff snapshot for the first attaching client. After a handoff the workspace tree stored by the old client may reference workspace IDs that differ from the new server's session workspace IDs; the client detects this mismatch (empty join between tree workspace order and session groups) and falls back to session-based reconstruction.

Prompt bar state (`first_prompt`, `latest_prompt`, `prompt_count`) is client-side only and not part of `SessionList` or the handoff protocol. During hot restart reattach,  reads the cold restart snapshot saved by the previous client and copies prompt data to matching panes by `conversation_id`.

### Cold Restart Restore

When the server crashes or is killed and relaunched, all PTY sessions are lost. The client detects a cold restart by receiving an empty `SessionList` while a restore snapshot exists on disk, then replays the previous window layout.

Content comes back too, not just layout: the server checkpoints its own state — the same `HandoffState` the hot handoff sends, per-session zstd replays included — to an AEAD-sealed dump on a dirty-gated 30-second interval and once more on SIGTERM/Ctrl+C, and a fresh server loads it and seeds each replayed launch's pre-crash scrollback into its new PTY session before the shell's first byte (see [[server#Server#Crash Recovery Dump]]). Recovery is keyed by the launch id the replay presents, so a killed window's content is never resurrected.

The restore pipeline has three layers:  persists per-window snapshots and a global index under `$XDG_STATE_HOME/{flavor}/restore/`,  captures the current layout, and  rebuilds the layout from a snapshot. Snapshots are saved on a debounced timer after every layout change. On explicit close or quit the snapshot is removed; on server crash it is preserved. Multiple windows are restored by having the first client claim the first index entry and spawn `--restore-child` processes for the rest, so only the bootstrap client fans out additional windows. Because a true cold restart connects to a fresh server that already assigned new window IDs in `Welcome`, the client reapplies geometry from the claimed snapshot's original window ID before replaying panes, and feeds that same geometry into the replay so pane grids are sized from the saved logical dimensions instead of `window.inner_size()` — which is unreliable in the same synchronous block because `request_inner_size` and `set_maximized(true)` are async on most compositors and have not yet been acknowledged. The claim step prunes stale index IDs whose per-window snapshot file is missing or unreadable before computing the remaining-window count, which prevents partial restore-state corruption from spawning duplicate fresh windows.

### Remote Control Path

Features 013 and 014 run the same pipeline between two machines: a client dials the owner's Tailscale or local-network listener, completes mutual TLS and device approval ([[protocol#Remote Protocol#Preamble Handshake]]), then speaks the ordinary message catalogue.

The PTY stays on the host. [[server#Remote Control#Control Authorization]] enforces exclusive control or shared participation. Local and remote desktops have separate bounded output queues per connection. [[protocol#Remote Protocol#Remote Transport]] describes the optional binary encoding for PTY output and replay. The desktop writer flushes every frame, including the last one before it waits for a reply.

The [[client#Remote Control#Reconnect State Machine]] redials the same host and assigned window without repeating uncertain input. A probe reply shares the ordered stream with bulk replay. Reading bytes extends its deadline within a fixed limit, but only the reply can confirm a round trip. A relayed Tailscale route can still add latency outside Scribe.

### Mobile Session Path

A phone authenticates on the same listeners, then pulls bounded authoritative frames instead of joining the window pipeline. Its input reaches the PTY only through an explicit per-session lease.

The preamble carries a session-profile offer with reserved desktop version zero,
so an old server refuses it as an ordinary version mismatch and never admits a
window claim. A new server selects the profile after the identity or device
approval gate and serves one request at a time: catalog, attach by UUID, frame
reads captured under the image-then-Term lock order, bounded pixel slices,
claims and sequenced input. No desktop sink is installed and no PTY bytes queue
behind a slow phone; a changed scene or lost control is reported on the next
read rather than resent. Desktop windows that opt in receive per-session holder
and request inventories with generations, so their already queued input is
fenced at the PTY write boundary across a complete claim and release.
