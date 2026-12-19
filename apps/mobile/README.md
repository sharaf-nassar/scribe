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
- Three screens: computers, one computer's windows, one session. Each window
  lists its workspaces as entries and draws the chosen one beneath them as
  the desktop draws it: a bar of tabs over the pane cards of the showing tab,
  each pane showing its session's current screen. Tabs switch and panes open
  there. Sessions waiting on a person are listed first, and the search field
  turns the windows into a flat list. A host too old to describe its windows
  gets the list only.
- Type the way the computer's Sharing setting decides. Set to share, the
  phone types alongside the computer from the moment a session opens and
  takes nothing, its size included. Otherwise the phone views until it takes
  control, which the computer can require approving. The computer's status
  bar and tabs show the phone either way.
- Attach as an observer and view bounded canonical frames. Drag to scroll back
  and to pan a wide session, pinch to change local text size, fit the whole
  width with one tap, and long-press to select and copy the screen's text.
- Cancel connections on backgrounding. Reconnect with bounded backoff after link
  failures without changing host ownership or replaying input.
- Explicitly take/release control of one session and type straight into it.
  A key row above the keyboard adds Esc, Tab, arrows and Ctrl and Alt, which
  arm for the next key on one tap and lock on a second. A sheet of further
  keys covers Ctrl chords, navigation keys, F1 to F12 and shell symbols. A
  hardware keyboard types straight into the session. Compose is a separate
  multi-line field with autocorrect and dictation, sent only on Insert or
  Send. Paste previews the clipboard and sends it only after confirmation,
  bracketed when the program asked for that, up to 4000 bytes. Text a
  keyboard is still composing is never sent. Uncertain delivery stays
  visible and never triggers an input retry.
- Screen capture is disabled on Android to protect terminal data and recent-app
  previews. No terminal history is persisted on the phone.

- Render classic Kitty, Unicode-placeholder and Sixel placements from bounded
  canonical pixel pulls, retaining at most 8 MiB per session. Over-budget scenes
  are labeled instead of painted partially.

Third-party notices open from the first screen's menu. After changing `rust/Cargo.lock`,
run `python3 apps/mobile/generate-notices.py` to rebuild `assets/rust-licenses.txt`.

The first screen lists Scribe hosts advertising on the local network, searched
when it opens and on pull to refresh; connecting still verifies the host
fingerprint.

The look and interaction design is `specs/031-mobile-session-client/design.md`.
`SCRIBE_SHOTS=<dir> flutter test test/screens_test.dart` writes a picture of
every staged screen, since the app blocks device screenshots.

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
PTYs, then verifies the real host fingerprint sheet, session list, viewport,
explicit control, directly typed text, Ctrl+C, release and Android encrypted state.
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
Add `--share` to run the same flows against a fixture host that shares its
sessions, where the phone types without taking control.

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

Measured again 2026-12-17 on the same phone and network after the interface
was rebuilt: key press to painted echo 40 ms median, 51 ms at the 95th
percentile and 69 ms worst; reconnect to a painted viewport 211 ms; over 408
frames, build time 8.2 ms at the 95th percentile and 10.6 ms at the 99th,
raster time 5.2 ms and 5.6 ms. A plain profile build idles on the first
screen at 241 MB with 134 MB of graphics, as before.

Memory with a keyboard on screen is higher than the figures above, which
never raised one: the earlier soak filled its text field through the
controller. The first time any on-screen keyboard appears, window-buffer
memory (Android's "EGL mtrack") grows by 64 MB, four full-screen buffers on
this display, and does not come back when the keyboard hides. A stage-by-stage
probe showed nothing else moving it, and focusing the plain session search
field alone reproduces it, so it is not the terminal or the key row. With the
harness attached the soak therefore plateaus near 355 MB once it types,
against the 256 MiB target. Whether those buffers can be avoided or released
is open. Screen transitions slide and never fade, which keeps a transition
from needing a full-screen offscreen buffer.

Measured 2026-12-18 with the window picker in place, same phone and network:
key press to painted echo 41 ms median, 54 ms at the 95th percentile and
87 ms worst. From tapping a saved computer to a painted session passed
through the windows screen and a separate window screen, since removed, and
took 455 ms. Build time was
7.9 ms at the 95th percentile and 11.1 ms at the 99th, raster time 5.1 ms and
5.8 ms. The 20-reconnect soak plateaued near 350 MB with 202 MB of graphics,
unchanged, so drawing the previews did not move memory.

Builds currently use development signing, including local release-mode builds.
Do not publish these artifacts. GPL/distribution review and signing ownership
remain separate gates. Do not upgrade or restart a user's live Scribe server
without explicit approval.
