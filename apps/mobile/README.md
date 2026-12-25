# Scribe mobile

Android-first Flutter client with a portable Rust connection core. Development
status: session observation and explicit text/key input under validation.
Input lifecycle and device verification remain release gates. This is separate from the installed
`Scribe Probe` diagnostic app; its Android package is `dev.scribe.scribe_mobile`,
and `dev.scribe.scribe_mobile.test` for the debug and profile builds tests run.

## What it does

The app shows the terminal sessions of a computer running Scribe and types
into them, the way that computer's Sharing setting allows. It reaches the
computer over the local network or Tailscale, by mutual TLS to a computer
that has approved this phone, and a demo computer inside the app stands in
when there is none to reach.

What the app does, and why, is written once, in the repository's knowledge
graph, and not repeated here:

- `lat.md/client.md`, "Mobile Session Client": the screens, trust and
  pairing, typing and control, images, the project bar and board, the demo
  computer, what the app asks of a phone, and self-update.
- `lat.md/architecture.md`, "Mobile Session Client" and "Mobile Release":
  where the app sits, and how it is built, signed and published.
- `lat.md/test.md`, the sections named "Mobile": what each test holds the app
  to.
- `lat.md/protocol.md`, "Mobile Display Frames", and `lat.md/server.md`,
  "Mobile Session Observation": the wire and the computer's side of it.

The look and interaction design is `specs/031-mobile-session-client/design.md`.
A change to behaviour is recorded in `lat.md/`; this file changes when how
the app is built, run, tested or released does.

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
cargo fmt --manifest-path rust/Cargo.toml --check
cargo clippy --manifest-path rust/Cargo.toml --all-targets --locked -- -D warnings
cargo test --manifest-path rust/Cargo.toml --locked
cargo build --manifest-path rust/Cargo.toml --release --locked --jobs 4
flutter test test
flutter build apk --debug --target-platform android-arm64,android-x64 --split-per-abi
```

FRB 2.13's native-assets backend builds and bundles the library, but its host-test
loader still uses `rust/target/release/`. The explicit host build above supplies
that documented non-packaged loader location. Android loads its bundled library;
no custom native loader or generated binding patch is used.

Two generators run by hand and their output is committed. The first is the
bridge to the app's Rust side, written from `rust/src/api/simple.rs`. Rerun
it after any change to that file, a private function included, since their
names appear in the output. It is
`cargo install flutter_rust_bridge_codegen --version 2.13.0 --locked`, and it
calls `cargo expand`, which this Rust needs at
`cargo install cargo-expand --version 1.0.112 --locked`. The second, Pigeon, turns
`pigeons/device.dart` into the Dart caller and the Kotlin and Swift interfaces
for what the app asks of the phone (saved state, the network search, the VPN
check, its version, what the phone is called); rerun it after changing that
file. CI runs both and
fails if the committed output is not what they produce.

The app's Rust side is its own Cargo workspace, so the repository's `just`
recipes and pre-commit hooks do not reach it: the `cargo` lines above are its
format, lint and test checks, and CI runs the same ones. The generated
`rust/src/frb_generated.rs` and `lib/src/rust/` are never edited by hand.

After changing `rust/Cargo.lock`, run `python3 apps/mobile/generate-notices.py`
to rebuild `assets/rust-licenses.txt`, which the first screen's menu shows as
the third-party notices.

## Test

`flutter test test` runs on the machine that built the Rust library, with no
phone and no computer to connect to. `SCRIBE_SHOTS=<dir> flutter test
test/screens_test.dart` also writes a picture of every staged screen, since
the app blocks device screenshots. The tests in `integration_test/` need a
device and are run by hand.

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
The driver never connects to a user's Scribe server.

- `--soak 100` runs one hundred real reconnects with one command each, verifies
  the PTY received exactly those commands, and rejects growing process memory.
- `--profile` runs the same test through `flutter drive --profile`, the
  closest build to release the harness supports. Debug figures say little.
- `--share`, added to the soak or to `--latency`, runs it against a fixture
  host that shares its sessions, where the phone types without taking control.
  The viewer test is about taking control, so `--share` alone is refused.
- `--latency` times key echo, frames and reconnect recovery against an echoing
  fixture. Add `--lan ADDRESS` so the phone connects over Wi-Fi: the default
  `adb reverse` tunnel adds tens of milliseconds to back-to-back exchanges and
  is not valid latency evidence.

What those runs measured, and when, is in `MEASUREMENTS.md` beside this file.
Add to it; do not rewrite an earlier entry.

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
check, the phone's name) and `ios/Runner/PrivacyCover.swift`. Nothing is signed
or distributed yet: there is no App Store Connect record, and the app has not
run on a real iPhone. It does not update itself; the App Store would.

An iPhone differs from Android in two things a tester will notice, both
described in `lat.md/client.md`: it can tell the computer only that it is an
"iPhone" or "iPad", where Android sends the name its owner gave the phone, and
it sends a paste of one line without the preview, because iOS has already
asked; text with a line break is previewed on both.

## Demo computer

"Demo computer" on the first screen opens a host that lives inside the app
(`rust/src/demo.rs`) and answers the same session protocol as a real
computer, over an in-memory pipe, so nothing in the app treats it specially.
It uses no network, needs no pairing or approval, and is never saved.
`lat.md/client.md` describes it under "Demo computer".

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

## Release

Every Scribe release carries the app as `scribe-mobile.apk`, so one link
always downloads the newest:

    https://github.com/sharaf-nassar/scribe/releases/latest/download/scribe-mobile.apk

The desktop settings window shows that link as a QR code on its Remote page.
Beside the APK each release carries `scribe-mobile.json`, one line naming the
APK's version, version code, size and SHA-256, which installed apps read to
learn whether a newer one exists.

The `mobile` job of `.github/workflows/release.yml` builds both from the tag
on every release, and `.github/workflows/mobile.yml` builds and tests the app,
without the signing key, on any pull request or push to `main` that touches
what it is made from. `lat.md/architecture.md` says why, under "Mobile
Release".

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

A released app updates itself from the manifest of the latest release;
`lat.md/client.md` describes how, under "Self-update".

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
