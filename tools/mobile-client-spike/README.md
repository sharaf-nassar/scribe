# Mobile client portability spike

Isolated feasibility work for `scribe-8wnk.2`. This is not a remote Scribe client.
It opens no Scribe connection, creates no shell or PTY, and cannot modify live sessions.
The production design is in `specs/031-mobile-session-client/`.

## Rust probe

`core/` uses the same pinned Alacritty fork as the desktop client, Scribe's actual
replay encoder/decoder, and source-includes the existing pure palette and CPU
image-scene modules. It does not link GPUI or `scribe-server`. The source includes
are deliberately temporary until the portability spike justifies shared crates.
The dependency graph still contains Alacritty's `rustix-openpty` dependency;
absence of PTY calls at runtime is not proof that the dependency is eliminated.

```sh
cargo test --manifest-path tools/mobile-client-spike/core/Cargo.toml --locked
cargo run --manifest-path tools/mobile-client-spike/core/Cargo.toml --locked --example fidelity
```

The diagnostic projects a small fixture into the current `ScreenSnapshot` fields,
runs the production replay encoder, then compares replay plus subsequent bytes
with continuous parsing. It is not the production server's snapshot function or
an end-to-end attachment oracle. Its deliberately narrow projection should not
be reused as a new server implementation.

Host results on 2026-09-25: nine tests passed, including seven existing palette
tests and the production image scene's empty-replay test. Plain ANSI text survives.
The diagnostic exposes missing combining marks, current SGR for following output,
inactive primary-screen content, split escape sequence continuation and Kitty
keyboard state. These are known fidelity blockers, not passing mobile acceptance
criteria. One 256-byte canonical RGBA image and its placement commit successfully.

## Flutter surface

`app/` connects the native probe through generated flutter_rust_bridge bindings.
A fixed-grid canvas paints the Rust cell data and one production-assembled RGBA
placement using the existing JetBrains Mono font. Its composer keeps incomplete
IME text local and submits committed Unicode once. Reset, visible-state replay
and the fidelity report are explicit diagnostic actions. There is no host picker
or remote control yet.

The canvas is a baseline, not full terminal-renderer parity: bold/italic text,
underline styles, image clipping/z-order and production keyboard encoding need the shared
core work. The bridge has typed, readable failure records and explicit native
object/image cleanup. Only generated bridge code owns the required unsafe FFI;
the diagnostic core forbids unsafe code.

```sh
cd tools/mobile-client-spike/app
flutter pub get
flutter_rust_bridge_codegen generate
flutter analyze
flutter build apk --debug --target-platform android-arm64,android-x64 --split-per-abi
flutter -v test integration_test/probe_test.dart -d emulator-5554 --reporter expanded --timeout 60s
```

The integration test exercises the actual Rust library, Unicode composition
isolation, exactly-once local submission, rendered wide-glyph pixels, constrained
keyboard layout and the diagnostic report. The screen scrolls when the keyboard
reduces available space; this does not resize the Rust grid. The tap helper waits
for a genuinely hit-testable target because native IME metrics can arrive after
Flutter's first scroll reveal. It simulates
IME editing events through Flutter; it does not replace real Gboard/Samsung IME,
hardware keyboard or physical-device performance verification. The Android app
has a distinct `dev.scribe.spike.scribe_mobile_spike` identity and uses debug
signing even for local release-mode measurements. It is not a store artifact.

## Toolchain

User-authorized installation is under `~/.local/share/scribe-mobile-sdk/`.
It leaves shell startup files untouched.

```sh
. "$HOME/.local/share/scribe-mobile-sdk/env.sh"
```

Flutter 3.47.5/Dart 3.13.4 and flutter_rust_bridge_codegen 2.13.0 are pinned for this
spike. Flutter's release manifest and Android's published download table supplied
SHA-256 checksums, verified before extraction. The selected Android build uses
API 36, build tools 36.0.0 and Flutter's NDK 28.2.13676358. Flutter analytics is
explicitly disabled. API 36 platform, platform tools, build tools, NDK, CMake and
a Google APIs x86_64 emulator image are installed. Bridge generation also installed
its required `cargo-expand` 1.0.126 helper.

The reviewed `native_toolchain_rust` 1.0.4+0 dependency hardcodes Android API 35.
`app/hook/build.dart` overrides its compiler/linker environment through the
supported builder API to use Flutter's actual `targetNdkApi`, matching the app's
API 26 minimum. It also enforces the committed Cargo lockfile and four build jobs.
This is a build compatibility correction, not proof of execution on Android 8.

Both `aarch64-linux-android` and `x86_64-linux-android` core checks passed using
NDK 28.2 and API 26 compilers. This checks Rust/C dependencies; it does not link
or execute the full Android application.

Both arm64 and x86_64 debug APKs built, and Dart analysis passed. APK ZIP alignment
and every packaged native library's ELF load alignment passed the 16 KiB checks;
the bridge has no PTY/process-spawn dynamic imports. Reproduce the artifact checks
with `python3 tools/mobile-client-spike/check-apks.py` after sourcing the SDK env.

The full Android integration regression passed on the API 36 x86_64 emulator
(final run `b4431ae6e`, 28 seconds including cached build/deploy). The wide-glyph check
was first observed failing with zero ink in the second cell, then passed after
painting all backgrounds before glyphs. A real landscape keyboard exposed a
fixed-column overflow; the scrolling layout now passes a regression that asserts
an actual 800x150 render surface while preserving the 40-column terminal. It uses
IntegrationTest's surface-size API rather than assuming fake display metrics
change the device's render constraints.

Some Flutter test runs stalled before test-harness registration and timed out
without assertions. Bounded reruns passed; the startup cause remains unresolved
and is tracked in `scribe-8wnk.11`. Use a separate process deadline as well as
`--timeout`, since the latter does not bound suite loading. Never count a stalled
loader as a passing test.

Physical-device IME/performance, 16 KiB device execution and real remote attachment
remain separate proofs. The production checkpoint decision is tracked in
`scribe-8wnk.10`; the overall portability spike stays open for its remaining gates.
The user explicitly deferred iOS execution; no iOS build or device result is claimed.

Final debug APKs are under `app/build/app/outputs/flutter-apk/`:

- `app-arm64-v8a-debug.apk`: SHA-256 `607d6bbde2ab14981346edfe5d2a9b118d6fe6177b4d4f00d017fc5b6fb4eff2`.
- `app-x86_64-debug.apk`: SHA-256 `62c63edb320b6cc736d081dde49f1934c1c92dc0dfc5fdbf70099d80d5b7aeed`.

The final run rebuilt both APKs, rechecked packaging/native imports, passed Rust
clippy with warnings denied and all nine host tests, then shut down the emulator.
