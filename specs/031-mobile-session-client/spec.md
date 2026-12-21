# Android-first mobile session client

Status: production observation and explicit input verified on an isolated emulator; graphics, approval control, geometry ownership and release hardening remain open.
Date: 2026-09-25. Baseline: `5381e21`. Tracking epic: `scribe-8wnk`.

## State-transfer amendment

The production attach tests reproduce the five replay gaps. The mobile profile
will receive authoritative display frames and effective input modes from the
host, rather than reconstructing an ANSI parser. See
[the checkpoint decision](checkpoint-decision.md). This supersedes the parser
extraction/replay portions of the original proposal below; shared UI, transport,
input encoding and graphics logic still apply. Text/image commit coherence and
free-claim control are implemented; graphics transport and rendering remain gates.

## Decision

Build one Flutter application for Android first, with a reusable Rust connection
and terminal core. Retain iOS scaffolding, but defer iOS execution as the user
requested on 2026-09-25; ship the iPhone application later. Reuse the existing LAN/Tailscale listeners, trust
policy, PTYs, output queues, and terminal behavior. Add authenticated session
access independently of window ownership.

The recommendation is conditional on the portability/rendering gates below.
[Research](research.md) records alternatives and primary sources.
[Session protocol](contract.md) defines the proposed host/client contract.
[Distribution and licensing](distribution-licensing.md) records the rightsholder
and dependency inventory behind the pending channel decision.
These documents authorize no live upgrade, installation, licensing change or
store publication.

## Product contract

A user chooses a Scribe host, sees its authorized live sessions, opens one, and
can view or explicitly control it. Opening a session does not rearrange desktop
panes, focus another desktop window, seize a whole window, or resize another
session. Back, app suspension and network loss detach the phone without ending
the terminal process.

A session means a server-owned `SessionId`, corresponding to an individual
terminal tab/pane. A workspace region or a Beads/settings surface is not a
terminal session and is outside this feature. The first app displays one active
session at a time; it can choose sessions from any window on the selected host.

Amended 2026-12-20: an open session now shows, read-only, what the desktop
shows around the same terminal, the CI run bar of its project and its Beads
board. They are reached through a session and are never sessions themselves.
See [the design](design.md) and [the contract](contract.md).

The first usable Android release supports:

- Saved hosts with explicit LAN or Tailscale transport and existing host ports.
- Authenticated session listing with title, workspace context, CWD, AI state,
  active geometry and control state. Window identity is context, not navigation
  or an authorization token chosen by the phone.
- Live text and terminal graphics within declared resource limits, retained
  scrollback, selection/copy, explicit paste and usable terminal keys.
- Observe-first attachment and explicit per-session control/release.
- Foreground reconnect and authoritative resynchronization after network loss,
  screen lock, process eviction, host warm upgrade and session movement.
- Clear refusal, stale-screen, session-ended, permission and resource-limit
  states. Partial/degraded image content is labeled, never silently hidden.

Do not include local shells, SSH, embedded Tailscale, cloud accounts/relays,
background push notifications, desktop window management, remote update controls,
file transfer, remote configuration editing or terminal creation/closure APIs.
Normal terminal input still has its ordinary shell power, including `exit` and
Ctrl+C. Viewing and typing are different security states, not different labels
on the same unrestricted connection.

## Architecture and code reuse

The mobile app communicates directly with the existing host server.

```text
Android Kotlin adapters                 Future iOS Swift adapters
  credentials, NSD, lifecycle              Keychain, Bonjour, lifecycle
              \                            /
                Flutter application
        host/session screens, gestures, IME,
         terminal canvas, accessibility
                       |
           generated Dart/Rust boundary
                       |
            portable Rust mobile client
    session protocol + TLS + reconnect + terminal
            model + input + CPU image scene
                       |
        existing LAN/Tailscale host listener
                       |
          session access and control gate
                       |
           existing LiveSession / PTY
```

### Proposed source boundaries

Extract only code with two actual consumers. The names below are planned, not
existing APIs or a demand to reorganize the whole workspace in one change.

| Location | Responsibility | Must not depend on |
| --- | --- | --- |
| `crates/scribe-remote-core/` | Portable session-profile DTOs, bounded framing/replay primitives, identity/SPKI/TLS logic and transport errors; shared with host and clients | GPUI, PTY spawn, desktop keyring, launchd, systemd, Tailscale LocalAPI |
| `crates/scribe-terminal-core/` | Display-only terminal state, replay application, synchronized updates, normalized input encoder, selection and canonical image scene | GPUI, platform windows, socket ownership, PTY ownership |
| `apps/mobile/` | Flutter UI, mobile terminal painter, application navigation and platform adapters | Desktop client layout or settings state |
| `apps/mobile/rust/` | Thin generated binding crate composing the two Rust libraries and owning each live connection | A second protocol or terminal implementation |
| Existing server | Authentication, session inventory, per-session access/control, lifecycle and canonical terminal state | Flutter, Dart or mobile UI state |

Keep generated binding code separate from handwritten APIs. Lock Rust/Dart
versions together and check regeneration in CI. Audit its native ABI, allocation
ownership and teardown. Resolve generated FFI's necessary unsafe code through a
reviewed narrow boundary consistent with repository lint rules, never by relaxing
workspace-wide safety checks. Do not expose the entire legacy
`ClientMessage`/`ServerMessage` enum through FFI. Mobile receives typed host,
session, connection-state and render data, with typed errors.

Move stable portable shared types where needed and re-export them from current
locations to contain desktop churn. Do not pull `scribe-server` into mobile to
reuse TLS. Do not build a generic plugin system or a backend abstraction with no
second implementation.

The desktop client should adopt the extracted pure terminal/input modules so
fixes are actually shared. GPUI event conversion and paint remain desktop-owned.
Its Alacritty dependency is a Zed fork, while the server uses a separate upstream
version: sharing code must preserve that fact until parity is demonstrated.

### Rendering and FFI

Rust owns parser state, terminal history, synchronized-update timing, image scene
assembly and input encoding. It publishes immutable viewport snapshots. Flutter
owns font measurement/shaping, raster painting, gestures, text composition and
accessibility. Grid occupancy and character width come from terminal semantics,
not from counting Dart UTF-16 units or measuring proportional glyph advances.

Use one terminal canvas/render object. Start with bulk visible-row snapshots,
not one Flutter widget per cell. Paint backgrounds and decorations by runs,
cache unchanged row layout, and paint cursor/selection without rebuilding the
entire application. Preserve combining marks, wide-cell spacers, underline
styles, box drawing and image-placeholder metadata.

The connection/parser runs away from Flutter's UI thread. Notify Dart that a
new revision exists at most once until consumed; Dart pulls the latest viewport
at its frame cadence. Dropping intermediate render snapshots is allowed;
dropping arbitrary ANSI bytes is not. Bound transport, parser, image and FFI
queues independently. If parsing cannot keep up, request a fresh authoritative
replay through the existing server recovery strategy.

No raw GPU pointers cross the initial FFI. A native texture renderer is a
measured fallback, not a parallel implementation. Images cross as bounded bulk
RGBA definitions when they change, not as base64 or as repeated per-frame pixel
copies. Dispose Flutter image resources on replacement, detach and memory
pressure; test texture loss when the app resumes.

### State transfer fidelity

Reuse `attach_flow`'s commit-consistent capture and existing replay decoder
bounds. Audit the checkpoint representation before treating replay as complete.
Current `ScreenSnapshot` does not carry all combining characters, Kitty keyboard
state, inactive-screen state or parser continuation state.

The first spike must show which omissions affect real reattachment and define
the minimal versioned sidecar/checkpoint extension that closes them. It must
restore both visible state and the state needed to process the next byte. A
snapshot taken in the middle of an escape sequence needs a safe parser boundary
or the pending sequence state. Resetting the client and forwarding a sequence's
suffix alone is not correct.

Server terminal responses, including device queries and image acknowledgements,
remain server-owned. A display-only client must never send parser-generated
replies back as if they were user input; multiple viewers would otherwise answer
one query multiple times.

## Session access and desktop coexistence

A mobile connection authenticates through an existing remote listener, then
enters the session protocol. It does not register a synthetic `WindowId`, insert
a `WindowShare` participant, move the session, or use an agent API credential.
The existing remote transport enablement and authorization remain prerequisites.
No extra always-on listener or duplicate master enable setting is needed.

Authenticated session inventory covers the host user's authorized live sessions.
The first version inherits the same-user host trust model, not multi-user sharing
or arbitrary per-session ACL administration. Still validate every operation
against the authenticated connection and current session attachment. A listed
UUID is not a bearer capability.

### Sharing or taking control

One host setting, `remote.sharing_mode`, decides how any remote device gets to
type, a phone as much as another desktop. It was added for desktop window
sharing (feature 015); since 2026-12-18 the phone follows it too, where it
had ignored the mode and always needed a lease.

| Setting | Another desktop | A phone |
|---------|-----------------|---------|
| Take control (`single_controller`, default) | takes over the window; the displaced machine freezes under a banner and takes it back with one key | takes one session's input with a lease |
| Share (`free_for_all`) | every machine types | types alongside the computer, no lease |

There are exactly these two. Feature 015 also had a take-turns mode
(`shared_single_typist`); it was removed on 2026-12-18 with its claim,
request and grant messages, and a config file that names it loads as take
control. "A phone taking control" (at once, or after this computer approves)
is a separate option that applies only under take control.

A sharing host hands out no lease. A phone types as soon as its first
viewport has arrived, the computer keeps typing, and nothing is taken from
anyone: focus reporting, clipboard routing and geometry stay the computer's.
The phone never resizes a shared session; it pans, zooms or fits the width
locally. This follows the one complaint that recurs across tmux, WezTerm and
mosh users, a small client shrinking everyone else's terminal, so only a
device that explicitly took control may take the size too.

Changing the setting takes effect at once. Turning sharing on ends every
lease and pending request, so the computer is never left locked out of a
session it now shares. Turning it off stops leaseless input at the PTY
boundary; the phone is back to viewing and may take control.

Sharing is opt-in and applies to devices this computer already trusts: those
approved on it once, whichever route they come by. There is no per-session
consent step in this mode, which is why the computer always shows who is
connected (see below), and why shared typing is refused with
`DesktopUpdateRequired` while a desktop attached to the session's window is
too old to show it.

Clipboard requests a shared session's programs make are the computer's to
answer under its own OSC 52 policy, exactly as when no phone is connected:
the computer is typing there too and its programs need the clipboard. The
phone is never a clipboard endpoint. This is no new exposure, since a device
allowed to type can already run any command.

### Presence on the computer

Every desktop window is told about every connected phone or tablet: its
name, the session it has open and whether it is viewing, sharing, asking for
control or controlling. The status bar names the device, in the warning
colour while it controls one of that window's sessions, and lists each
device with what it is doing on hover. A tab whose session a device has open
carries the remote mark, in the accent colour while the device controls it.
Before this the computer showed nothing until a key was pressed in a
controlled pane.

### Observation and input control

Attach defaults to observation unless the host shares. A viewer can receive
output, scroll locally and copy selected text. It cannot send keys, paste,
mouse reports, focus events or resize the PTY. The server enforces this even
for a forged client.

Add one optional mobile control lease to each live session. Without it, current
window authorization behaves as before. While it exists, only its holder may
send user-originated input to that session. Desktop and other remote windows
continue showing live output, and all other sessions keep their existing input
rights. This is an override for one session, not a rewrite of window sharing.

An explicit mobile claim follows the existing acquisition policy: free claim
when permitted, otherwise request/grant through the eligible current controller.
A local owner can always explicitly reclaim. A request with no eligible approver
fails as unavailable under request/grant policy; it never silently grants itself.
Granting an exclusive mobile lease in a FreeForAll window temporarily gates only
that session, and the UI says so.

Release removes the override and restores the existing window policy. It does
not select a new window holder or change the sharing mode. A mobile reconnect
always returns as a viewer. Server upgrade, session exit, ownership transfer,
revocation or expired heartbeat invalidates the lease and advances its epoch.

Desktop must show the affected pane's controller and an explicit reclaim action.
If an attached desktop client cannot represent this state, refuse mobile control
with `DesktopUpdateRequired`; observation remains possible. Existing clients
must not accept typing that is silently discarded without explaining control.

The gate covers GUI input, paste, mouse/focus events, resize, and direct
agent/CLI PTY writes. Agent writes retain their existing policy checks and fail
as busy while another controller owns the session. They do not silently reclaim.
Internal terminal replies are not user input and keep their existing path.
Revalidate lease/epoch at the serialized PTY write boundary to prevent queued
input from passing after a reclaim.

### Geometry

A session has one authoritative PTY geometry. Two simultaneous arbitrary TUI
layouts cannot be produced by giving the same PTY two different sizes.

Observation preserves that geometry. Phone rotation, keyboard appearance and
pinch zoom change the local viewport, not `TIOCSWINSZ`. Offer horizontal pan and
an explicit fit-to-width view, never an automatic unreadably small font.

A controller may keep desktop geometry or explicitly choose `Fit terminal to
phone`. That action changes only the selected session. While mobile owns sizing,
store the latest desktop requested size but do not let its normal resize loop
fight the phone. On release/reclaim/expiry, restore the newest eligible desktop
size through the ordinary paced resize and snapshot path. If there is no eligible
desktop viewer, retain the last valid size. The existing shared-window minimum
calculation must skip an individually overridden session.

Resizing, font changes and replay application are ordered. Render a replay at its
announced dimensions before displaying its content. Never feed it into the old
local grid and resize afterward.

### Lifetime and movement

A phone detach removes its sinks and control state only. It never calls
`CloseSession`, `CloseWindow`, `QuitAll`, or a server upgrade action. Explicit
host-side closure still ends the session and produces a terminal-ended state.

Workspace/window movement changes catalog context while the session keeps its
UUID. Mobile viewing follows that UUID if authorization still holds; a move
revokes mobile input control before publication. Audit window transfer and sink
cleanup so they do not accidentally discard independent session observers.
A new cold-restored session is a new session; do not reconnect by matching only
its title, CWD or AI conversation label.

## Connectivity, identity and platform adapters

Use the installed Tailscale app as the route and nothing more. Support saved
MagicDNS names and Tailscale node IPs first. Never assume the phone has a local
Scribe server or readable Tailscale LocalAPI. A host saved as reached over
Tailscale requires the installed VPN route; validate this on both platforms,
including app-based exclusions, and dial the Tailscale one of the addresses its
name resolves to. Keep LAN and tailnet addresses as explicitly different
connection methods: they differ in default port and in that check. Do not
identify trusted machines by matching their display names; a computer is the
key it presents, so one already trusted at another address is recognised
without asking again.

(Amended 2026-12-19. The Tailscale method was plaintext, with the host
admitting phones of its own Tailscale account through WhoIs; a tagged host has
no account and admitted none. See spec 013 research D2.)

Both methods use the same mutual TLS identity and host approval, and one
approval covers both. Mobile creates its
own identity, never downloads the host's private key. On first connection, show
and confirm the host fingerprint, then pin it. Host approval of the phone and
phone verification of the host are separate decisions. A changed key on a saved
host requires explicit re-pairing; mDNS TXT records are discovery hints only.

Android stores an encrypted PKCS#8 blob using a Keystore wrapping key; iOS uses
a device-only unlocked Keychain item. The baseline uses exportable software
Ed25519 material temporarily in process memory for rustls, not a claim of
hardware-backed Ed25519 signing. Exclude credentials from backup/transfer,
redact logs, avoid generic debug serialization, and clear transient buffers where
supported. Key loss is a typed re-pairing state, never a reason to store plaintext.

Use small OS adapters for discovery, local-network permission, credential
storage, network/lifecycle notifications and user-initiated clipboard access.
Use Flutter platform channels or a narrowly scoped maintained plugin only after
its source, release support and privacy behavior have been reviewed.

## Mobile lifecycle

The user-visible connection states are:

```text
Disconnected -> Connecting -> Authenticating / Awaiting approval
             -> Listing sessions -> Attaching / Replaying -> Viewing
Viewing -> Requesting control -> Controlling -> Viewing
Viewing / Controlling -> Reconnecting -> Replaying -> Viewing
Any active state -> Suspended -> Connecting on foreground
Attached -> Ended / Revoked / Incompatible / Resource limited
```

Input needs a completed replay and either `Controlling` with a current lease or
a host that shares, where `Viewing` is replaced by `Sharing` and the two
control states never occur.
Transient failures retry while foregrounded with jittered exponential backoff,
starting around 500 ms and capped at 15 s. Permission denial, disabled remote
access, identity change and protocol mismatch stop automatic retries with an
actionable explanation. Switching host/session cancels the old generation;
a late callback cannot revive it.

On backgrounding, best-effort release control and close the attachment. Preserve
only host/session identifiers, viewport preferences and unsent local composition,
not a durable terminal transcript or queued remote input. A missed lifecycle
callback is handled by server lease expiry. On return, reauthenticate, verify the
session still exists, and replace state through replay. A visible old frame is
marked disconnected until the new replay commits.

Input already submitted at a connection failure can have an unknown outcome.
Never resend it automatically. Transport receipts confirm PTY write completion,
not shell command execution. Surface an interruption during a paste/command so
the user can inspect the terminal before acting again.

No background polling or notification service in the first release. Local
in-app AI attention indicators update while connected. Future push notification
requirements need a separate design because they change infrastructure and
terminal-metadata locality.

## Mobile interaction design

This is an Operate surface for a developer checking or controlling existing
work from a phone. The principal flow is host, session, terminal. Window layout
reconstruction does not appear in the navigation.

The visual direction was chosen on 2026-12-17 and is recorded, with the
implemented interaction details, in `design.md`. The paragraph below is the
earlier open question.

Two visual directions remain available for a later visual review: a restrained
terminal instrument using shared Scribe fonts and theme-aware terminal colors,
or a more conventional platform utility using native navigation and control
styling. Recommend the terminal instrument. This document fixes behavior and
hierarchy, not an approved visual mockup. Desktop settings `DESIGN.md` is scoped
to settings and is not applied wholesale to this new surface.

- Host list: flat rows with name, connection method and last outcome; add/edit
  address and discover LAN are explicit actions. An empty list explains how to
  enable existing remote access on the host.
- Session list: searchable rows grouped by workspace, showing title, short CWD,
  AI attention and controller. Sessions with duplicate names remain distinct.
  A disconnected host does not display stale rows as live.
- Terminal: small host/session header, persistent textual `Viewing` or
  `You control this session` state, terminal viewport, and an anchored key row
  above the software keyboard. Connection loss remains visible over the frame.
- Key row: Esc, Tab, sticky Ctrl/Alt, arrows, keyboard toggle and an overflow
  menu for less frequent keys. Modifiers have visible and accessible latched
  state and clear on detach. Ctrl+C must be usable without a hardware keyboard.
- Direct terminal input is the default after control. IME composition remains
  local until committed. Disable autocorrect/smart punctuation for direct input.
  A multiline composer can send an explicit bracketed paste; opening it does
  not submit anything. Confirm multiline/control-character paste according to
  the applicable paste policy.
- Scrolling is local history navigation by default. Application mouse/scroll
  forwarding is an explicit input mode, allowed only while controlling, with
  coordinates transformed through pan/zoom. Long-press selection must not also
  send a terminal click.
- Back first dismisses keyboard/composition or a local overlay, then releases
  and detaches. It never closes the host process. Reclaim/resize actions state
  their effect on the shared session before committing.
- Start with 48 dp touch targets, readable UI text around 16 sp, a 4/8 dp spacing
  rhythm and lightly rounded controls. Reuse licensed JetBrains Mono for terminal
  text and evaluate the existing IBM Plex Sans UI face. Font size is adjustable;
  accessibility text scaling must not implicitly resize a viewed PTY.
- Expose an accessible transcript/selection view with throttled announcements,
  semantic labels for keys and control state, and TalkBack/VoiceOver navigation.
  Do not dump every changing cell into a live announcement region.

Validate portrait, landscape, small screens, tablets, software/hardware keyboards,
large text, reduced motion, loading/empty states, long titles, denied permissions,
approval pending, expired control, host sleep and a session that exits mid-attach.
Hover states apply when a pointer is connected; they cannot be the only way to
find an action.

## Resource and security design

Terminal bytes, replay, images, titles and links are untrusted. Keep the current
frame/decompression limits and add negotiated smaller mobile budgets. Bound the
number of sessions, requested history, grid allocation, image definitions,
placements, pending approvals, frames and total bytes. Overflow must either
resynchronize or report a typed limit, never allocate from an unchecked size.

Render canonical RGBA only. A terminal image must not name a file, URL or shared
memory object on the phone. Do not advertise graphics support until all required
placement and replay behavior passes. Where a scene exceeds negotiated memory,
reuse a truthful empty-scene plus resource diagnostic rather than repeatedly
reconnecting to the same oversized replay.

OSC 52 reads/writes are denied for the initial mobile profile unless explicit
clipboard capability and user-consent handling are implemented. User-initiated
copy/paste are separate. Opening a hyperlink always requires a user action and
a supported scheme; remote terminal output cannot launch apps or resolve local
phone paths automatically.

Keep credentials and transcripts out of diagnostics. Log state transitions,
error categories, timings and bounded identifiers, not terminal payloads. Cache
no terminal transcript on disk by default. Use an obscured app-switcher preview;
explicitly decide screenshot policy rather than accidentally leaking content.

## Verification and performance gates

These are release targets, not measurements obtained during research. Record
hardware, OS, SDK versions, server build, workload and network conditions with
every result. Use a real mid-range Android phone, a second vendor/IME, and a real
iPhone for lifecycle/input proof; emulators alone do not satisfy release gates.

| Gate | Required evidence |
| --- | --- |
| Portability | Rust library builds for Android arm64 and emulator x86_64, plus iOS arm64 and simulator arm64 on macOS; no linked PTY spawning, GPUI or desktop service dependency. All native Android artifacts pass 16 KiB alignment/runtime checks. |
| Isolation | Observe/control one of several sessions across two windows; all unrelated geometry, focus, input and ownership remain unchanged. Forged session/profile/control frames fail server-side. |
| Rendering | Server/client state oracle over shell, Vim/Neovim, htop, Claude/Codex/Pi, wide/combined Unicode, alternate screens, keyboard modes, DECSYNC, terminal images and history. Attach during continuous output and inside split escape sequences. |
| Lifecycle | Lock/unlock, background suspension, force-stop/app eviction, rotation, Wi-Fi change, Tailscale reconnect, airplane mode, host sleep, approval cancellation, revocation, warm upgrade and cold restart. No duplicate command/paste, accidental close or silent reacquisition. |
| Ownership | Concurrent claim/grant/reclaim, expiry, queued input, agent writes, window sharing modes and workspace movement. A revoked epoch cannot affect the PTY; desktop reclaim remains reachable. |
| Compatibility | Current and previous supported session protocol versions, legacy desktop peers, unknown optional fields, unknown required features, unsupported renderer capability and clear update guidance. |
| Memory | Bounded parser/replay/scene/FFI state during firehose output and repeated detach. Initial target under 256 MiB app PSS for the declared typical workload, with no monotonic growth over 100 reconnects. Freeze measured image/history budgets in the spike. |
| Rendering speed | Typical 80x24 through 160x60 terminal: 60 Hz interaction target, p95 build/raster work each within 16.7 ms in profile/release mode. No repaint loop for a static screen beyond cursor behavior. |
| Input latency | Under stable LAN RTT <=20 ms, p95 local echo latency <=100 ms. Under stable 100 ms RTT, target <=180 ms. Measure loss/reconnect separately; do not attribute an AI tool's response time to terminal latency. |
| Recovery | After authentication and link recovery, <=2 s to usable state for the reference text replay <=1 MiB compressed. No input until state/control agree. Larger replays show progress and cancellation. |
| Slow link | 1 MiB/s host burst, 120 ms RTT and 2% packet loss: desktop remains responsive, phone memory stays bounded, eventual phone state matches host after catch-up. Use an isolated network test environment. |
| Accessibility/input | Gboard and Samsung IME composition/deletion, Bluetooth keyboard, multiline paste, sticky modifiers, TalkBack and later VoiceOver. Hardware and software paths must not double-submit text. |

Reuse existing keyboard fixtures, image chronology fixtures, attach-lossless
oracles, session lifecycle and remote auth tests. Add targeted tests for genuinely
new invariants, not getter/DTO mirrors. Extend the end-to-end rig to drive the
actual mobile UI and compare against the authoritative host terminal.

## Delivery sequence

Implementation status and dependencies live in Beads, not checkbox lists here.
Each stage ends at a concrete user-reachable proof.

1. **Portability and fidelity spike (`scribe-8wnk.2`).** Minimal Flutter terminal
   surface backed by extracted Rust state, generated bindings, real IME input and one replay/image
   fixture. Build Android now; iOS execution is user-deferred and remains an
   explicit gate before iPhone delivery. Compare xterm.dart only as a bounded benchmark
   if it meaningfully reduces renderer work. Produce dependency/license inventory,
   replay-gap decision and measurements. Do not start broad production UI first.
2. **Portable code and session host path (`scribe-8wnk.4`, `scribe-8wnk.5`).**
   Extract shared modules incrementally, preserving desktop checks. Add session-profile negotiation, bounded inventory,
   observer attach/detach and profile output encoding over existing transports.
   Prove one phone sees a session without changing desktop behavior.
3. **Control and sizing (`scribe-8wnk.6`).** Add per-session leases, desktop
   indicator/reclaim, all-path PTY write authorization, resize override and restoration. Verify races,
   expiry and legacy desktop refusal. Input requires completed replay parity.
4. **Android application (`scribe-8wnk.7`).** Saved hosts, identity pairing,
   catalog, terminal keys, scrolling/selection/images, permission and lifecycle adapters. Ship an internal
   signed APK after real-device recovery and accessibility checks.
5. **Release hardening (`scribe-8wnk.8`).** Compatibility fixtures, mobile resource budgets, hostile
   payloads, native library audit, documentation, reproducible signing and optional
   store preparation. Resolve intended distribution/license decisions before
   publishing. No live host upgrade without separate approval.
6. **iPhone delivery (`scribe-8wnk.9`).** Reuse Flutter and Rust; finish Swift adapters, signing,
   privacy declarations, VoiceOver and real-device lifecycle tests. Earlier iOS
   compile/input gates prevent this from becoming a late rewrite.

## Decisions still requiring product or measured evidence

The architecture can proceed to a spike with these clearly marked defaults:
Android internal distribution first, Android API 26+ as a proposed minimum,
one active session, observe-first, exclusive explicit control and keep-desktop
geometry by default. Recheck minimum OS against the chosen stable Flutter release.

Before store-oriented implementation, establish the intended Android/iOS
publication channels and who can authorize licensing changes (`scribe-8wnk.3`). Before production
renderer work, close the portability, replay-fidelity and memory/performance
gates. Before visual UI implementation, confirm the mobile visual direction.
These are scoped gates, not reasons to delay the research or invent extra
infrastructure now.
