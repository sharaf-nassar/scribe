# Session access protocol design

Status: v1 is under implementation and not frozen for release. Authenticated
observation and explicit free-claim text/key input pass isolated Android tests.
Graphics transport, approval-based control and geometry overrides remain incomplete.
Date: 2026-09-25. Tracking: `scribe-8wnk`.
See [product/architecture](spec.md) and [research](research.md).

## Implemented boundary

The current profile uses `List`, `Attach`, `Read`, `Detach`, `Claim`, `Release`,
`Input` and `Ping` over one authenticated connection. A host whose welcome
carries `layout: true` also answers `Layout` (each window's workspaces, tabs
and panes, read-only) and `Previews` (the current screen of up to twelve
sessions, text only, with no attachment). The flag is additive: the profile
version stays 1, older hosts omit it and are never sent either request. `Read` pulls authoritative
row-run frames; it does not install a desktop sink or replay ANSI on the phone.
`ControlStatus.shared` (additive, absent from older hosts) says the host shares
the session: the connection types with no lease, sending `Input` with epoch
zero, which never names a lease. Such a status carries no epoch and offers no
claim, `Claim` and `Resize` are refused, and input is sequenced per
attachment exactly as a lease would sequence it. An app that predates the
field sees a session it can only view.
A host whose welcome carries `project: true` (additive, 2026-12-20) also
answers `Project` and `Board`: the CI runs the host is showing for a
workspace's project with what its Beads board holds, and that board's issues
by lane. Both name a workspace, not an attachment, because a project is a
workspace's and the connection can already see every session. Both name the
revision their sender holds and are sent content only when it is not the
current one. `Project` is a read of the host's memory and starts nothing;
`Board` says someone is looking and has the host read the board again once
its copy has aged. They are read-only and give a phone what specs 023 and 024
give any remote viewer: the run bar and the compact board, with no job
trace, issue detail, writes or dismissal.

The first shape of these requests, the same day, was scoped to the
attachment, sent everything on every poll, used the time of a board's read
as its version, and let the poll itself start board reads. It was replaced
before any build carrying it was published.
Viewport reads and accepted input renew a 15-second lease. Request-and-grant
policy returns `ApprovalRequired` until its approval workflow is implemented.
Committed text excludes control characters and can explicitly append Enter.
Virtual key strokes use server modes and include a release when required.

`Welcome.session_controls` gates desktop readiness negotiation. Full inventories
carry session generations; queued desktop keys/paste, agent input and clipboard
replies cannot inherit permission through a complete claim/release cycle.
Uncertain mobile or desktop input is never resent automatically.

Text capture and image publication share the image-before-Term lock order.
Resize and sync-timeout effects reach canonical images before capture can proceed.
A mobile capture waits for synchronized presentation to finish, with cancellation
and a five-second deadline. Image-bearing views currently refuse explicitly.
The conceptual operations and resource negotiation below describe the remaining
release contract, not additional operations already accepted by the server.

## Scope and invariants

This profile exposes existing live sessions to authenticated remote clients
without admitting those clients into desktop window ownership. It runs over the
current remote listeners and preserves their identity, enablement, admission,
revocation and audit rules.

1. No session data before remote authentication and any required device approval.
2. No synthetic window claim, session move, desktop focus change or implicit PTY
   resize when a phone lists or observes sessions.
3. No user-originated PTY input without a current per-session authorization decision.
4. No silent control inheritance after reconnect, revocation or server replacement.
5. No second terminal reply authority: the server answers terminal queries.
6. No unbounded queue or allocation, including at the Flutter bridge.
7. No assumption that desktop's exact protocol version is mobile's version.
8. Detach releases resources and control, never the host PTY itself.

The server can continue serving legacy window clients and new session clients
concurrently. A session-profile connection cannot switch into the legacy general
command dispatcher after authentication.

## Transport bootstrap and negotiation

Retain the existing four-byte big-endian length plus MessagePack framing, default
ports, pre-auth frame limit, handshake timeout and per-transport admission caps.
Both transports are mutual TLS with explicit device approval on the host; LAN
additionally activates only on a trusted network. (Until 2026-12-19 the tailnet
was plaintext with host WhoIs/same-account authorization and its own
`RemoteHandshake` preamble; see spec 013 research D2.)

Extend the existing `LanHello` preamble with an optional,
serde-defaulted session-profile offer. Extend the corresponding success/refusal
reply with a selected profile or typed unsupported-profile reason. Existing
window clients omit the offer and retain exact `REMOTE_PROTOCOL_VERSION`
behavior. New fields must not weaken authorization or cause fallback after a
session-profile refusal.

Conceptual offer:

```text
session_profile = {
  versions: [1],
  required_features: ["terminal_state_v1"],
  optional_features: ["terminal_images_v1"],
  limits: { max_frame_bytes, max_replay_bytes, max_history_rows,
            max_image_scene_bytes }
}
```

Bound versions/features/strings in the preamble. Select the highest mutually
supported session version and return effective limits, intersecting the client's
proposal with server ceilings. Client-proposed limits may only reduce resource
use, never raise server ceilings. An unknown required feature refuses; an unknown
optional feature is omitted. Client accepts only a version it actually offered.

A session-only client uses reserved legacy version `0` plus this offer. No
released desktop protocol uses `0`. An old server therefore returns its ordinary
version refusal instead of accidentally allowing a window claim. A new server
recognizes the offer after authentication and independently selects the session
profile. It never treats `0` alone as an accepted legacy version. A missing
selected-profile reply is `SessionAccessUnsupported`, not an invitation to send
legacy `Hello` or take over a window. Add explicit old/new framing fixtures for
both transports before release.

LAN approval still precedes session data. The mobile dialer also checks the
observed host SPKI against its saved host pin before sending session operations.
First-use confirmation binds that actual key, not the address, display name or
mDNS TXT identity. A saved pin mismatch stops reconnection pending explicit
re-pairing. This is additional mobile client verification, not a claim that the
current desktop `NoServerPins` path already performs it.

After profile selection, read only the bounded session-profile message enum.
Unknown mandatory message types fail with a typed protocol error and close;
unknown optional metadata fields can be ignored. Never fall through to agent,
update, file, environment, workspace or window operations.

mDNS may add an optional session-version advertisement. It is only a discovery
hint. Do not hide a host merely because its desktop `protovers` differs from the
mobile app's build; the authenticated profile handshake decides compatibility.

## Compatibility policy

The initial session protocol is v1. Its deployed schema and fixtures are frozen
separately from `REMOTE_PROTOCOL_VERSION`. Shared implementation types do not
authorize changing deployed wire semantics. Use explicit mappings when evolving
legacy `ServerMessage`, AI enums or terminal payloads would change the profile.
Unknown future AI labels become an explicit unknown/display value, not a decoder
failure that disconnects the terminal.

A newer server retains v1 while adding a future v2; the minimum planned support
window is the current and previous session major. Removing a major requires an
explicit release decision and update guidance, not an incidental desktop bump.
Mandatory terminal/image semantic changes require profile or feature versioning.
Optional unrelated desktop features do not break a phone.

A new server capability for desktop clients, proposed `session_control`, advertises
pane-level control notices/reclaim and geometry override handling. Observer
access does not require that capability; granting mobile control does when an
attached desktop peer would otherwise be silently gated.

## Connection identity and initial exchange

After negotiation, `SessionHello` identifies this connection's display label and
implemented renderer features. The host returns `SessionWelcome` with selected
version/features/limits, a connection identifier and a server instance epoch.
The epoch changes when the serving process is replaced. It invalidates pending
requests and input rights, even when a warm handoff preserves session UUIDs.

Trust identity comes from the transport, not a client-supplied device name.
Request IDs are connection-local monotonically increasing integers. Each client
instance has one active session attachment in v1; switching requires an explicit
detach followed by attach, and discards old callbacks by connection/attachment
generation.

Do not persist control leases in handoff or cold-recovery dumps. A warm handoff
can restore the PTY and session identity; the phone reattaches as a viewer. A
cold-restored replacement process cannot be substituted using a matching title.

## Operations

Names below describe wire intent; exact Rust API signatures are established in
the protocol implementation and recorded with compatibility fixtures.

| Client operation | Host outcome | Authorization/effect |
| --- | --- | --- |
| `ListSessions(request_id)` | Bounded catalog plus catalog revision | Authenticated host-user scope; no control registration |
| `AttachSession(request_id, session_id, history_rows, renderer_features)` | Attachment accepted, then authoritative replay and readiness | Session exists, is visible to principal and fits required renderer capabilities; observer by default |
| `DetachSession(request_id, attachment_id)` | Detached | Removes only that attachment; releases its lease |
| `RequestReplay(request_id, attachment_id)` | New replay generation | Read permission on current attachment; bounded/rate limited |
| `ClaimControl(request_id, attachment_id)` | Granted lease, request pending or typed denial | Existing acquisition policy and desktop capability checks |
| `ReleaseControl(request_id, attachment_id, lease_epoch)` | Control state update | Current holder only; stale release cannot revoke a newer holder |
| `Input(request_id, attachment_id, lease_epoch, input_seq, bytes)` | Input receipt or typed rejection | Current holder, sequence/epoch valid, replay ready; at most 4 KiB payload |
| `Resize(request_id, attachment_id, lease_epoch, size)` | Effective geometry then ordered state resync | Explicit size owner; only selected session |
| `Focus(request_id, attachment_id, lease_epoch, focused)` | Acknowledgement/state update | Effective controller; observer app focus never changes host focus |
| `Heartbeat(request_id, lease_epoch?)` | Pong plus current control state | Liveness; renew only a matching holder's lease |

Server events include catalog invalidation, selected-session metadata, control
state/request outcome, geometry changes, replay/live terminal records, session
exit, policy revocation and connection shutdown. Full catalog refresh can follow
a coalesced invalidation while the picker is visible; do not stream every session's
terminal output merely to populate the picker.

Catalog fields are bounded display values: session UUID, workspace/window context,
title, shell/provider label, CWD, AI state, geometry, renderer requirements and
controller description. Do not send environment envelopes, launch secrets,
process memory, saved prompts or a whole host configuration. The existing
256-session host ceiling bounds inventory; also bound metadata strings and
encoded response bytes. A catalog UUID confers no authorization by itself.

No create/close-session, window-control, action-dispatch, hook, agent-control,
trust-store-management or upgrade operation is accepted in v1. Local owners keep
using existing local-only trust/settings paths.

## Attachment, replay and live ordering

An attachment has an unguessable identifier bound to the authenticated
connection and the exact `SessionId`. Revalidate it on every operation. It stays
separate from `WindowShare` participants and does not contribute a viewport to
window minimum-size calculation.

The authoritative-frame decision replaces the proposed mobile PTY sink with
bounded pull. Capture one committed text/image state; never open a second PTY
reader or a shadow parser. Reuse existing canonical image transaction records
and scene validation when adding graphics. A slow phone cannot accumulate a
queue of PTY bytes behind its current request.

The remaining graphics transport needs an explicit completed-frame transaction.
The earlier replay notation below describes its ordering requirement; text is
now a validated row-run frame rather than ANSI replay chunks:

```text
ReplayBegin(attachment, generation, geometry, source_commit, limits)
  text replay chunks and any versioned terminal-state sidecar
  canonical image replay records for the same committed state
ReplayCommit(attachment, generation, through_commit)
  ordered live terminal records after that commit
```

Chunks have bounded ordinal/size/total-count accounting. A receiver validates
all announced lengths, counts, geometry and decompressed bytes before publication.
An incomplete replay is discarded. The old screen may remain visible as stale,
but cannot accept input. Publish text, effective modes and image state together;
never show a new image scene over an old text grid.

The replay carries the effective server grid. Build the destination at that grid
before feeding content. Preserve the retained-history offset/trim semantics and
server image generation/sequence rules. A history limit is explicit and visible,
not presented as the complete transcript. Initial requested history is a tail of
up to 2,000 rows, further bounded by negotiated bytes; server history can remain
larger. Arbitrary older-history paging is a later protocol addition if needed.

The accepted checkpoint decision uses authoritative display frames instead of a
client ANSI checkpoint. See `checkpoint-decision.md` for production evidence. `session_frame::capture` reads the server's real Term,
including combining text, cell styles and effective input modes. Parser state,
saved cursors, margins and inactive grids remain on the host. The next complete
frame reflects the host's result after a partial sequence or screen switch.

This changes the proposed text-transfer representation above: a mobile receiver
replaces validated row runs, not raw ANSI. Frame coalescing can discard
intermediate display states without losing parser bytes because only the server
parses them. The server capture and production attach-path comparisons are now
implemented, with authenticated transport and verified image/text commit
coherence. Graphics delivery and measured bandwidth remain release gates.

For overflow, replace the staged snapshot rather than accumulating output.
Preserve image generation/sequence rules; do not duplicate already captured
state or publish only part of a transaction. TCP delivery is ordered, but server backlog shedding and local
replay generation changes still require explicit reset handling. One slow phone
must not slow PTY reads or another viewer.

The profile has its own bounded request/response enum. Reuse image replay
preflight and immutable canonical pixels; never duplicate a legacy socket into
an unbounded mobile relay queue. New control/receipt records need equivalent
bounded accounting and cannot be discarded as terminal backlog.

## Per-session control

Maintain an optional control lease alongside `LiveSession`, not a window claim.
It contains the holder connection/attachment, an increasing epoch and a
server-monotonic expiry. Current input and viewport requests renew a 15-second
lease; Ping alone does not renew control. These are product behavior defaults, verified under the device/network
matrix before freezing; TCP keepalive alone is too slow for prompt control release.

Default authorization is the existing window policy. A granted mobile lease
replaces user-input/resize authority for that one session. Explicit desktop owner
reclaim revokes it immediately at the serialized session boundary; lease expiry,
release and disconnect remove the override and restore the underlying policy.
They do not grant a different mobile participant control.

Control claims honor free-claim or request/grant configuration. Store at most one
bounded pending mobile request per session; concurrent requests return busy.
Grant/deny must revalidate requester, approver, session and control epoch. A
request does not keep an expired holder alive. A move, revoke, exit, requester
cancel or approver disconnect cancels pending requests with a typed result.

The local owner's reclaim is unconditional after its own existing authorization.
A desktop client without `session_control` cannot participate in silent
per-session gating: refuse a mobile grant while it is a relevant attached peer.
If such a client attaches during a mobile lease, revoke that lease before enabling
its baseline input and restore the desktop geometry policy. Do not leave a legacy
client apparently able to type into a gated pane.

Every user-input path, including agent/CLI writes, checks the current gate at the
actual serialized write boundary. Serialize lease change and bounded PTY writes
per session, without holding the global registry/window locks across I/O. Define
a bounded write deadline and typed partial/unknown outcome; a backpressured PTY
cannot indefinitely prevent reclaim. Internal device-query responses remain
server-owned and do not take a human-input lease.

Server receipts mean `written`, `rejected`, or `partial_or_unknown`. `written`
means bytes reached the PTY write path, not that a shell executed a command.
`input_seq` prevents a duplicate in the same lease/connection from applying twice.
Do not retain an exactly-once command journal or resend unacknowledged input after
reconnect. A lost receipt is an unknown outcome, even if the peer reconnects.

Pastes use the same input admission. The implemented `Paste` action accepts
text with tabs and line breaks as its only control characters, within the
4 KiB ceiling, and the host adds bracketed-paste markers by terminal mode. A canceled/disconnected bracketed paste may
have partially reached the application; do not reconnect and replay the entire
paste. Clear local modifiers/composition submission state and report interruption.

## Geometry authority

Observer attach includes no resize request. A controller's explicit resize
creates a per-session geometry override. Save subsequent eligible desktop size
requests as the restore target, and prevent shared-window grid recomputation
from touching that overridden session.

On release, expiry, reclaim or ownership movement, clear the override and apply
the latest eligible desktop target through existing resize pacing and snapshot
publication. With no eligible desktop size, keep the current valid size.
Rotation, keyboard inset and local font zoom have no implicit server effect while
observing. Live geometry changes are ordered before content encoded for the new
grid, and invalidate cached paint layout.

## Resource profile

Initial proposed mobile ceilings are subject to the measured portability spike;
never increase the existing server hard ceilings to satisfy mobile requests.
The deployed values must be explicit in the negotiated reply and fixtures.
The current observer uses fixed v1 ceilings while the complete negotiation is
being implemented; it is not yet the release contract.

- Pre-auth: retain current approximately 8 KiB preamble cap and bounded holds.
- Post-auth mobile frame: 8 MiB maximum; replay/image chunk data at most 1 MiB.
- Text replay: 8 MiB total compressed, 32 MiB total inflated, at most 2,000
  requested history rows initially. Reduce the history tail to fit with an
  explicit truncation indicator; never drop the visible grid silently.
- Image scene: start with 8 MiB canonical retained RGBA for a phone attachment,
  subordinate to existing server replay Keep-budget preflight. Account staging,
  committed copies, Flutter images and GPU allocation separately.
- Input: existing 4 KiB per-frame ceiling; bounded outstanding input and paste
  bytes. Stop accepting additional input when the bound is reached.
- Connection: retain existing eight authorized connections per transport. A
  phone uses one connection for the catalog and active session, not one per row.
- Grid allocation: validate dimensions, multiplication and complete allocation
  cost against an explicit terminal-memory budget before constructing a Term.
  The spike fixes that budget and representative largest supported geometry.

A required unsupported graphics feature refuses attachment with the actual
required capabilities. A supported scene that exceeds negotiated resource
limits receives an explicit empty-scene/resource diagnostic, following the
existing truthful image-degradation strategy. Do not pretend that missing images
rendered successfully or enter an endless replay/disconnect loop.

No unlimited replay retry loop. After a bounded replay failure, stop with a typed
error and retry action. Large text/grid state that cannot fit even without history
is a resource refusal, not an out-of-memory crash. "Any session" means sessions
within advertised host/client capabilities and resource limits, not unbounded
memory on a phone.

## Required failure vocabulary

Distinguish connection/unreachable, local-network permission denied, remote
disabled, authentication refused, approval pending/declined/expired, host identity
changed, profile unsupported, required feature unsupported, desktop update
required, connection/participant busy, session not found/ended, attachment stale,
control denied/expired/revoked, replay invalid/resource limited and input outcome
unknown. Labels may be localized, but failure categories are stable.

No automatic fallback from a policy, trust or compatibility failure to a weaker
transport, window takeover, hidden new session or local shell.

## Validation scenarios

Protocol fixtures must cover old/new bootstrap on both transports, downgrade
refusal, unknown fields/enums, malformed bounds and capability mismatches.
End-to-end tests must prove multi-window isolation, attach/replay during output,
read-only forgery rejection, claim/reclaim and queued-input races, resize restore,
slow-client isolation, suspended/expired leases, revocation, session move/exit,
and warm/cold server replacement.

For each concurrent scenario, compare authoritative host state and received
mobile state; count actual PTY input, not only client acknowledgements. Exercise
the existing local agent write path as well as GUI input. Use a disposable host
or isolated test rig, never the user's live server without explicit approval.
