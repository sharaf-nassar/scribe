# Mobile distribution and licensing review

Status: evidence and options for a decision; no license change, signing or
publication is authorized by this document. Date: 2026-09-30. Tracking:
`scribe-8wnk.3`. This is an engineering review of the inventory, not legal
advice; the historical GPL/App Store record in [research](research.md) is
review evidence, not a conclusion.

## Rightsholder inventory

- The workspace, `scribe-remote-core` and the app's Rust adapter declare
  `GPL-3.0-or-later`. The repository `LICENSE` is GPL-3.0.
- `git blame` over the code moved into `scribe-remote-core` (frame, framing,
  bootstrap, session, client, TLS, keyboard, image scene, image geometry,
  Kitty placeholder table, terminal-image types) attributes every committed
  line to one author, Sharaf Nassar. The uncommitted mobile work has the same
  author.
- Three external commits exist in history: renderer ligature shaping
  (`1cbdfb0`), macOS baseline PATH (`31c2b75`) and font packaging
  (`ce46eff`). None touch the shared mobile core. They matter only if those
  files are later shared with the mobile app.
- Consequence: the single rightsholder of the shared core can grant a dual
  license or an App Store exception for that code today. Any later outside
  contribution to `scribe-remote-core` or `apps/mobile` needs an explicit
  license grant (DCO plus a stated relicensing right, or a CLA) or the option
  closes.

## Dependency inventory

Native mobile graph (`apps/mobile/rust`, 143 crates, normal dependencies):

| License family | Count | Examples |
| --- | --- | --- |
| MIT / Apache-2.0 dual (all spellings) | 101 | tokio, serde, rustls-pki-types, flutter_rust_bridge codegen support |
| MIT only | 18 | flutter_rust_bridge, dashmap, nom, mio |
| ISC and ISC/Apache mixes | 4 | rustls-webpki, untrusted, aws-lc-rs, aws-lc-sys |
| Apache-2.0 AND ISC | 1 | ring |
| BSD-3-Clause | 1 | subtle |
| Unlicense OR MIT | 3 | memchr, aho-corasick, byteorder |
| Zlib mixes | 2 | miniz_oxide, bytemuck |
| Unicode-DFS-2016 mix | 1 | unicode-ident |
| Missing `license` field | 1 | allo-isolate 0.1.27: its `LICENSE` file is Apache-2.0 |
| GPL-3.0-or-later | 2 | scribe-remote-core, scribe_mobile (this project) |

`aws-lc-sys` carries a compound expression that includes BSD-3-Clause and
MIT-0 components; it is the rustls backend selected by the workspace and
ships as compiled native code inside the APK.

Dart/Flutter: `flutter_rust_bridge` and `flutter_rust_bridge_hooks` (MIT),
`code_assets`, `hooks`, `ffi` (BSD-3-Clause, Dart authors), Flutter engine and
framework (BSD-3-Clause). JetBrains Mono is bundled under OFL-1.1 with its
license text shipped as an app asset.

No copyleft dependency other than Scribe's own code is present, so a
permissive or dual-licensed distribution of the client would not be blocked by
third-party terms. All third-party licenses require attribution in the app.
The host screen now opens Flutter's license page, which lists the Dart
packages, the bundled font and every linked crate from the generated
`apps/mobile/assets/rust-licenses.txt`.

## Channels

Android:

- Direct: a release-signed APK on GitHub Releases, installed by the user
  after allowing installs from the browser. Builds made without the release
  key use development signing and must not be published.
- Store: Google Play accepts GPL applications in general; the current Play
  developer terms still need a read before submission. F-Droid is the
  conventional channel for GPL apps and imposes no conflict.

iOS (started 2026-12-18; simulator builds only so far, no signing or
App Store Connect record yet):

- The FSF's 2010 enforcement against a GPL app on the App Store documents a
  conflict between GPLv2/v3 terms and Apple's distribution terms. Apple's
  current agreements have not been reviewed in this task.
- Options, in order of least change: (1) an App Store exception or dual
  license granted by the shared core's sole rightsholder before any outside
  contribution lands; (2) TestFlight or enterprise distribution, which is still
  under Apple's terms; (3) a separately licensed client that reuses only the
  wire protocol, which forfeits the shared Rust core.

## Open items for the decision

1. Decided 2026-12-18: Android ships as a signed APK attached to every
   GitHub release, reached by the stable latest-release link the desktop
   settings window shows as a QR code. Play and F-Droid stay open for later.
2. Decided 2026-12-18, on the rightsholder's instruction to do what makes
   most sense: `apps/mobile` and `crates/scribe-remote-core` carry an
   additional permission under GPLv3 section 7, the Scribe App Store
   Exception in `LICENSE-APP-STORE-EXCEPTION`, pointed to by a
   `LICENSE-NOTICE` in each directory. The project stays GPL-3.0-or-later
   for everyone; the permission lets anyone, not only the rightsholder,
   publish builds through Apple's and similar channels while the source
   stays available under the GPL. `CONTRIBUTING.md` keeps it valid as
   contributions arrive: a sign-off certifying the Developer Certificate of
   Origin, contributions to the two directories licensed with the
   exception, and no code from other GPL projects there. A dual license or
   a contributor agreement was not needed, because no right to relicense is
   being kept. Every commit touching the two directories is the
   rightsholder's; the four outside commits in the repository touch
   neither. The crate and package `license` fields stay
   `GPL-3.0-or-later`: SPDX has no identifier for an app store exception
   yet. The wording has not been reviewed by a lawyer. If the app ever
   links another Scribe crate, that crate must be brought under the
   exception first, with its outside authors' consent where it has any.
3. Decided 2026-12-18: one RSA 4096 release key, created by the
   rightsholder's instruction, valid to 2056. Its keystore and password live
   outside the repository on the rightsholder's machine and as the
   `ANDROID_KEYSTORE_BASE64` and `ANDROID_KEYSTORE_PASSWORD` repository
   secrets. The certificate's SHA-256 is recorded in `apps/mobile/README.md`
   and checked by the release build script. Still open: an offline backup of the
   keystore, and registering the package and key with Google before
   developer verification applies to direct downloads worldwide in 2027.
5. Decided 2026-12-18: the released app updates itself from GitHub Releases
   through Android's package installer. Google Play forbids that and F-Droid
   treats it as an anti-feature, so a build for either must be made without
   the updater and its two install permissions. Google's developer
   verification will cover these updates as well as first installs.
4. Done: the in-app third-party notice screen is generated from the crate
   license files. Regenerate it whenever `apps/mobile/rust/Cargo.lock` changes.

Nothing in the current tree changes license files. Release signing and the
release job exist; nothing is published until a release tag is pushed.
