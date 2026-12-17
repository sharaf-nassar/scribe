# Scribe mobile

Android-first Flutter client with a portable Rust connection core. Development
status: session observation and explicit text/key input under validation.
Input lifecycle and device verification remain release gates. This is separate from the installed
`Scribe Probe` diagnostic app; its Android package is `dev.scribe.scribe_mobile`.

## Current behavior

- Connect through an existing Scribe LAN or Tailscale listener after updating the
  host to a session-profile-aware build. Older hosts refuse cleanly; the app never
  falls back to taking over a desktop window.
- Verify LAN host fingerprints before session data flows. Device certificates and
  saved hosts are encrypted with Android Keystore AES-GCM in no-backup storage.
- Require an active OS VPN and a Tailscale-range destination for plaintext tailnet
  dialing. The user must enable Tailscale and include Scribe in its app routing.
- Browse host sessions, attach as an observer, view bounded canonical frames,
  request history viewports, change local font size, and explicitly select/copy text.
- Cancel connections on backgrounding. Reconnect with bounded backoff after link
  failures without changing host ownership or replaying input.
- Explicitly take/release control of one session, compose text locally, send it
  with or without Enter, and use virtual terminal keys. Ctrl and Alt latch for
  the next key. A hardware keyboard types straight into the session while the
  draft is empty. Paste previews the clipboard and sends it only after
  confirmation, bracketed when the program asked for that, up to 4000 bytes.
  Composition is never sent mid-edit. Uncertain delivery stays visible and never triggers an input retry.
- Screen capture is disabled on Android to protect terminal data and recent-app
  previews. No terminal history is persisted on the phone.

- Render classic Kitty, Unicode-placeholder and Sixel placements from bounded
  canonical pixel pulls, retaining at most 8 MiB per session. Over-budget scenes
  are labeled instead of painted partially.

Third-party notices open from the host screen. After changing `rust/Cargo.lock`,
run `python3 apps/mobile/generate-notices.py` to rebuild `assets/rust-licenses.txt`.

"Find hosts on this network" on the host screen lists Scribe hosts advertising
on the local network; connecting still verifies the host fingerprint.

Complete release compatibility, a mid-range device, a second vendor keyboard
and validation against a live host remain open.
Image-bearing viewports need a graphics-capable read; older text-only reads are
refused rather than silently losing images. iOS scaffold and shared code exist, but iOS storage/build/runtime integration
has not been verified and the user deferred iOS execution.

## Build

This app is an isolated Flutter/Cargo build rather than a Cargo workspace member.
The shared `crates/scribe-remote-core/` library is a normal workspace member.
Flutter 3.47.5, Dart 3.13.4, FRB 2.13.0, Rust 1.95.0 and NDK 28.2.13676358 match
the tested portability spike. `hook/build.dart` ensures native code honors the
app's actual Android minimum instead of the native helper's hardcoded API 35.

```sh
. "$HOME/.local/share/scribe-mobile-sdk/env.sh"
cd apps/mobile
flutter pub get
flutter_rust_bridge_codegen generate
flutter analyze
cargo build --manifest-path rust/Cargo.toml --release --locked --jobs 4
flutter test test
flutter build apk --debug --target-platform android-arm64,android-x64 --split-per-abi
```

FRB 2.13's native-assets backend builds and bundles the library, but its host-test
loader still uses `rust/target/release/`. The explicit host build above supplies
that documented non-packaged loader location. Android loads its bundled library;
no custom native loader or generated binding patch is used.

For the full Android UI integration test, start a dedicated emulator and run
`python3 apps/mobile/run-device-test.py --device emulator-5554` from the repository
root. The driver clears its test app's state, so a physical device needs the
explicit `--physical` flag; the phone then reaches the fixture through an
`adb reverse` tunnel. It launches an ignored, loopback-only server fixture with two in-memory
PTYs, then verifies the real host fingerprint dialog, session list, viewport,
explicit control, committed IME text, Ctrl+C, release and Android encrypted state.
The fixture checks exact input bytes on a raw slave without executing a shell.
`--soak 100` runs one hundred real reconnects with one command each, verifies
the PTY received exactly those commands, and rejects growing process memory.
Measured 2026-09-30 on the x86_64 API 36 emulator with a debug build and the
integration harness attached: PSS 183 MB at launch, 323 MB plateau, 324 MB
late maximum, no growth across the run. `--profile` runs the same test through
`flutter drive --profile`, the closest build to release the harness supports.
Measured 2026-12-16 on a Pixel 8 Pro (Android 17) over USB with a profile
build and the harness attached: PSS 202 MB at launch, a flat plateau near
290 MB from the tenth connection on, 292 MB late maximum. A debug build on the
same phone reached 595 MB and was still rising, so debug figures say little.
The profile plateau is about 27 MiB over the 256 MiB release target, and the
phone is a flagship, not the mid-range device the target is written for.
Android's summary puts 134 MB of that under Graphics, already present on the
idle host screen of a plain profile build (235 MB total without the harness).

`--latency` times key echo, frames and reconnect recovery against an echoing
fixture. Add `--lan ADDRESS` so the phone connects over Wi-Fi: the default
`adb reverse` tunnel adds tens of milliseconds to back-to-back exchanges and is
not valid latency evidence. Measured 2026-12-16 on a Pixel 8 Pro, profile
build, over Wi-Fi with a 12 ms average round trip: key press to painted echo
41 ms median, 55 ms at the 95th percentile and 65 ms worst, against a 100 ms
target. Reconnect to a painted viewport took 208 ms. Over 387 frames, build
time was 10.0 ms at the 95th percentile and 14.3 ms at the 99th; raster time
was 5.3 ms and 7.0 ms. Before the fixes of that day the same test measured a
253 ms echo: the host was invalidating the phone's images on every line of
output, input waited on the 50 ms read pacing, and each frame rebuilt the whole
screen with one text layout per cell. The driver never connects to a user's
Scribe server.

Builds currently use development signing, including local release-mode builds.
Do not publish these artifacts. GPL/distribution review and signing ownership
remain separate gates. Do not upgrade or restart a user's live Scribe server
without explicit approval.
