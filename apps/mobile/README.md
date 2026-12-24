# Scribe mobile

Android-first Flutter client with a portable Rust connection core. Development
status: session observation and explicit text/key input under validation.
Input lifecycle and device verification remain release gates. This is separate from the installed
`Scribe Probe` diagnostic app; its Android package is `dev.scribe.scribe_mobile`,
and `dev.scribe.scribe_mobile.test` for the debug and profile builds tests run.

## Current behavior

- Connect through an existing Scribe LAN or Tailscale listener after updating the
  host to a session-profile-aware build. Older hosts refuse cleanly; the app never
  falls back to taking over a desktop window.
- Verify the computer's fingerprint before session data flows, on the local
  network and over Tailscale alike: both are mutual TLS to a computer that has
  approved this phone, and one approval covers both. A computer already trusted
  at one address is recognised by its key at another, so reaching it over
  Tailscale after pairing at home asks nothing again. Device certificates and
  saved hosts are encrypted with Android Keystore AES-GCM in no-backup storage.
- A computer saved as reached over Tailscale is dialed at its Tailscale address
  and needs the OS VPN up: the user must enable Tailscale and include Scribe in
  its app routing. Tailscale is only the route; its accounts decide nothing.
- A demo computer is always on offer on the first screen: four sample
  sessions that run inside the app, for trying every screen with no computer
  to hand. It uses no network and saves nothing. See "Demo computer" below.
- A session inside a project shows one line under its header for what the
  desktop shows around the same terminal: the state of its GitHub CI runs
  and what its Beads board holds. One half opens every push with its
  workflows, where tapping a workflow copies the link to its run; the other
  opens the board, one lane at a time, where an issue opens to its full
  title and what blocks it. Both are read-only: a phone gets what any remote
  viewer of a window gets, so there is no issue detail, no editing and no
  dismissing a run. A finished run leaves on its own: the computer shows one
  that passed for ten minutes and one that failed for a day. It needs a
  computer updated to announce it.
- Four screens: computers, one computer's windows, one session, and that
  session's board. Each window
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
- A phone tells the computer what it is called, for the approval prompt and
  wherever the computer shows who is connected: on Android the name its
  owner gave it, or its model where there is none. An iPhone says only
  "iPhone" or "iPad", because iOS 16 and later keep the owner's name for it
  from apps, so two iPhones still look alike there. The name is a label; the
  computer trusts the phone's certificate.
- Attach as an observer and view bounded canonical frames. Drag to scroll back
  and to pan a wide session, pinch to change local text size, fit the whole
  width with one tap, and long-press to select and copy the screen's text.
- For fullscreen Pi, open **Session options > Scroll inside the app** and
  drag down to see earlier messages. This scrolls Pi on the computer too.
  The option requires typing permission and a host that reports fullscreen
  SGR mouse tracking. Choose **Scroll on this phone only** to pan locally.
- Cancel connections on backgrounding. Reconnect with bounded backoff after link
  failures without changing host ownership or replaying input.
- Explicitly take/release control of one session and type straight into it.
  A key row above the keyboard adds Esc, Tab, arrows and Ctrl and Alt, which
  arm for the next key on one tap and lock on a second. A sheet of further
  keys covers Ctrl chords, navigation keys, F1 to F12 and shell symbols. A
  hardware keyboard types straight into the session. Compose is a separate
  multi-line field with autocorrect and dictation, sent only on Insert or
  Send. Paste previews the clipboard and sends it only after confirmation,
  bracketed when the program asked for that, up to 4000 bytes. An iPhone
  sends a paste of one line without the preview, because iOS has already
  asked whether to allow the paste; text with a line break is still shown. Text a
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
refused rather than silently losing images. The iPhone app is built from the same project; see "iPhone" below.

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
dart run pigeon --input pigeons/device.dart
flutter analyze
cargo build --manifest-path rust/Cargo.toml --release --locked --jobs 4
flutter test test
flutter build apk --debug --target-platform android-arm64,android-x64 --split-per-abi
```

Two generators run by hand and their output is committed. The first is the
bridge to the app's Rust side. The second, Pigeon, turns
`pigeons/device.dart` into the Dart caller and the Kotlin and Swift interfaces
for what the app asks of the phone (saved state, the network search, the VPN
check, its version); rerun it after changing that file. CI fails if either
side has been edited apart from the definition.

## iPhone

The same app builds for iPhone under the identifier
`com.scribeterminal.mobile`. It needs a Mac with Xcode 26 or later:

```sh
cd apps/mobile
flutter pub get
flutter build ios --release --no-codesign      # compiles and links, unsigned
flutter test integration_test/device_test.dart -d <simulator>
```

No workflow builds the iPhone app: it is not released yet, and a Mac job on
every change bought nothing a release needs. Build and test it by hand on a
Mac, with `ios/simulator-test.sh <simulator> integration_test/device_test.dart`
and `python3 run-device-test.py --simulator <simulator>`, which are what the
job ran. The iPhone side lives in
`ios/Runner/Device.swift` (Keychain storage, the Bonjour search, the tailnet
check) and `ios/Runner/PrivacyCover.swift`. Nothing is signed or distributed
yet: there is no App Store Connect record, and the app has not run on a real
iPhone. It does not update itself; the App Store would.

## Demo computer

"Demo computer" on the first screen opens a host that lives inside the app
(`rust/src/demo.rs`). It answers the same session protocol as a real
computer, over an in-memory pipe, so nothing in the app treats it specially:
the windows screen, the pane previews, taking control, typing, the key row,
paste, scrollback and fitting a session to the phone all run on it, and so
do the project bar, its runs and its board: the demo's first workspace is a
made-up project whose last push finishes a few minutes after the app opens.
Its four sessions are scripts, and nothing is executed on the phone. One is a shell
with a few commands (`help` lists them), one an agent that asks permission
and then works, one a server printing a log, and one a note on connecting a
real computer. It uses no network, needs no pairing or approval, and is
never saved.

```sh
cargo test --manifest-path rust/Cargo.toml demo     # the host and its programs
flutter test test/demo_test.dart                    # the app's connection on it
ios/simulator-test.sh <simulator> integration_test/demo_test.dart
flutter test integration_test/demo_test.dart -d <android device>
```

### Notes for App Review

An App Store reviewer has an iPhone and no computer running Scribe, and
guideline 2.1 asks for a way to exercise the app. The demo computer is that
way. Paste this into "Notes" under App Review Information, and attach a
short screen recording of the app connected to a real computer:

> Scribe shows and controls the terminal sessions of the user's own Mac or
> Linux computer, which must be running the free Scribe desktop app. There
> are no accounts and no sign-in, and the app talks only to computers the
> user adds.
>
> To review without a computer, tap "Demo computer" on the first screen. It
> is a sample computer built into the app that works exactly like a real
> one: tap a pane to open a session, tap "Take control" to type (try `help`
> or `ls` in the first session, or answer `1` in the "agent" session), use
> the row of keys above the keyboard, drag to scroll back, and use the menu
> at the top right to copy text or resize the session.
>
> Connecting to a real computer additionally asks to use the local network
> (to find the computer), shows six words to compare with the computer's
> screen, and waits for the user to approve the phone on the computer. The
> attached recording shows that flow.
>
> To protect terminal content, the app shows a blank dark screen while the
> iPhone's screen is being recorded or mirrored, and in the app switcher.
> Single screenshots work. This is intended, like a banking app.

Because of that cover, the recording cannot be made with the iPhone's own
screen recorder: film the phone and the computer's screen with a second
camera, which also shows the six words matching on both. The listing text,
the answers App Store Connect asks for and the screenshots it needs are in
`APP-STORE.md`; the privacy policy is `PRIVACY.md`.

FRB 2.13's native-assets backend builds and bundles the library, but its host-test
loader still uses `rust/target/release/`. The explicit host build above supplies
that documented non-packaged loader location. Android loads its bundled library;
no custom native loader or generated binding patch is used.

For the full Android UI integration test, start a dedicated emulator and run
`python3 apps/mobile/run-device-test.py --device emulator-5554` from the repository
root. The driver clears its test app's state, so a physical device needs the
explicit `--physical` flag; the phone then reaches the fixture through an
`adb reverse` tunnel. The test app is a package of its own: debug and profile
builds install as `dev.scribe.scribe_mobile.test`, beside the released app,
whose saved computers a test run therefore never touches. Add `--tailscale
ADDRESS` with this machine's Tailscale address to run the same flows over the
real tailnet, from a phone that has Tailscale up. It launches an ignored, loopback-only server fixture with two in-memory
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
Add `--share` to the soak or to `--latency` to run it against a fixture host
that shares its sessions, where the phone types without taking control. The
viewer test is about taking control, so `--share` alone is refused.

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

## Release

Every Scribe release carries the app as `scribe-mobile.apk`, so one link
always downloads the newest:

    https://github.com/sharaf-nassar/scribe/releases/latest/download/scribe-mobile.apk

The desktop settings window shows that link as a QR code on its Remote page.
Beside the APK each release carries `scribe-mobile.json`, one line naming the
APK's version, version code, size and SHA-256, which installed apps read to
learn whether a newer one exists.

The `mobile` job of `.github/workflows/release.yml` supplies both. Like the
desktop builds it builds the app from the tag on every release, so the app's
version is always the release's and phones are offered every release, a
desktop-only one included. `.github/workflows/mobile.yml` builds and tests
the app on any pull request or push to `main` that touches what it is made
from (this directory, `crates/scribe-remote-core`, the root `Cargo.toml`, the
build script and the workflow), without the signing key, and publishes
nothing.

A build is `dist/ci/build-android-apk.sh <version>`: an arm64 release APK
whose version name is the release's and whose version code is derived from it
(0.2.5 is 2005). The same script builds one locally:

```sh
. "$HOME/.local/share/scribe-mobile-sdk/env.sh"
. "$HOME/.config/scribe-mobile-signing/env.sh"
dist/ci/build-android-apk.sh 0.2.5    # writes target/scribe-mobile.apk and .json
```

Release builds are signed with one permanent key. Its certificate is
`CN=Scribe Mobile, O=Scribe`, valid to 2056, SHA-256:

    c3ff350e7a4c66f89f8cec881d11c7217595cfc39b9a2692103f8a13feef5f6f

`apksigner verify --print-certs scribe-mobile.apk` shows it, and the script
refuses an APK with any other signer. It also refuses one whose native
libraries are not laid out for 16 KB memory pages, which newer phones require
and an NDK older than 28 does not produce; if `ANDROID_NDK_HOME` is set,
Flutter builds the Rust library with that NDK, so it must name 28.2.13676358.
Gradle takes the key from
`SCRIBE_ANDROID_KEYSTORE` and `SCRIBE_ANDROID_KEYSTORE_PASSWORD`; CI fills
them from the `ANDROID_KEYSTORE_BASE64` and `ANDROID_KEYSTORE_PASSWORD`
repository secrets. Android accepts an update only from the key that signed
the installed copy, so a lost key cannot be replaced: every user would have to
uninstall and start again. Keep a backup of the keystore and its password
somewhere other than one machine.

### Updates

A released app updates itself. At launch it reads the manifest from the
latest release; if that names a higher version code than its own, the first
screen offers the update, and one tap downloads and installs it. Because a
phone keeps an app alive for days, it also looks again when the user comes
back to it, once the last reading is a day old. "Check for updates" in that
screen's menu runs the same check on request. Nothing is downloaded before
the tap, and a check sends GitHub nothing but the request itself.

Android does the trusting: it replaces an app only with an APK signed by the
same key, so the app checks only that the download is the size the manifest
gave and is a newer build of itself. The first update asks the user to allow
Scribe to install apps and to confirm; on Android 12 and later the ones after
it install without a prompt. Installing closes the app, and the user opens it
again.

Only `dist/ci/build-android-apk.sh` turns this on, with
`--dart-define=SCRIBE_UPDATES=true`. A build for Google Play or F-Droid, both
of which forbid an app updating itself, would leave that out and remove
`REQUEST_INSTALL_PACKAGES` and `UPDATE_PACKAGES_WITHOUT_USER_ACTION` from the
manifest; no such build exists yet.

Without the signing variables a release-mode build is signed with the
development key, like debug and profile builds. Such builds are for
development and are not published; they never look for updates, and a phone
that has one must uninstall it before installing a released APK, because the
keys differ. iOS distribution and the licensing
review it depends on remain separate gates. Do not upgrade or restart a user's
live Scribe server without explicit approval.
