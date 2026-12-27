# Protocol

The IPC protocol defines all messages exchanged between the server and its clients over a Unix domain socket.

## Source Layout

`crates/scribe-common/src/protocol.rs` holds both message enums, the handshake constructors and the small types they share. Topic payloads and their logic live in private child modules.

Each child module is re-exported, so every `scribe_common::protocol::X` path is unchanged.

- `protocol/beads.rs`: Beads board, detail, write and epic-graph payloads.
- `protocol/ci.rs`: CI run-bar payloads and the shown-head retention rule, with its tests.
- `protocol/tree.rs`: the wire workspace and pane trees and the in-tree workspace moves, with their tests.
- `protocol/remote.rs`: Tailscale and LAN peer, refusal and trust payloads.
- `protocol/tests.rs` and `protocol/tests/*.rs`: the wire-shape tests, one file per topic.

## Transport

Messages use length-prefixed MessagePack encoding defined in [[crates/scribe-common/src/framing.rs#read_message]].

### Frame Format

Each frame is a 4-byte big-endian u32 payload length followed by the MessagePack-serialized message body.

[[crates/scribe-common/src/framing.rs#write_message]] flushes each frame before returning. Under backpressure, [tokio-rustls](https://docs.rs/tokio-rustls/0.26.4/tokio_rustls/#why-do-i-need-to-call-poll_flush) can buffer the last record after accepting every byte. Reading a reply cannot flush it. A flush failure ends the stream like any other write error.

The maximum payload size is 64 MiB; reattach payloads ride on the far denser zstd-compressed ANSI `SessionReplay` encoding, so routine attach traffic stays well below the cap.

Once the declared payload has been read in full, a MessagePack decode failure affects only that frame: the server discards it and reads the next prefix. Header/body I/O failures and oversized lengths close the connection because framing synchronization is not guaranteed. Mandatory remote preambles remain fail-closed before authorization. See [[server#Server#Startup#Frame Error Policy]].

#### Undecodable frames keep the stream aligned

[[crates/scribe-common/src/framing.rs#read_frame]] is the one place that says which read failures a long-lived reader may survive.

A payload that was consumed whole and did not decode comes back as `Ok(Frame::Undecodable)`, because the next read starts at the next frame. Everything returned as `Err` (a header or body I/O failure, an oversized length) is unrecoverable, because the declared frame may be only partly consumed. [[crates/scribe-common/src/framing.rs#read_message]] wraps it for one-shot callers and still reports the undecodable case as `ScribeError::Deserialization`.

[[crates/scribe-common/src/framing.rs#Undecodable]] also says whether the payload's `type` tag names a message the reader's enum has no variant for (`unknown_type`). The tag is offered to the enum's own derived decoder with nothing else in the message, and serde's typed unknown-variant hook answers, so there is no variant table to drift and no error text to match. A reader that pairs replies with requests needs the distinction: a message it has no name for cannot be an answer it is waiting on, while a known message with an unreadable body could be.

What to do with the frame is the reader's policy. The server skips every undecodable frame ([[server#Server#Startup#Frame Error Policy]]); the client skips only a message type it has no name for, on the local socket ([[client#GPUI Client Spike#Session Lifecycle#Frames from a newer server]]). The four `read_frame` tests in [[crates/scribe-common/src/framing.rs]] pin the alignment, the classification, the unchanged `read_message` contract, and that a cut or oversized frame is an error rather than an undecodable frame.

### Socket Path

The server socket lives at a platform-specific runtime directory selected by the active install flavor.

On Linux this is `/run/user/{uid}/scribe/server.sock` for stable installs and `/run/user/{uid}/scribe-dev/server.sock` for `scribe-dev`. On macOS it uses `~/Library/Application Support/Scribe*/run/server.sock` so GUI clients and launchd services share a stable path. All socket path logic is in [[crates/scribe-common/src/socket.rs#server_socket_path]].

### Security

Every connection is verified by checking the peer UID via `SO_PEERCRED` on Linux or `getpeereid` on macOS. Connections from a different UID are rejected. Admission is then charged against per-class caps — see [[server#Server#Startup#Local Admission]].

Window and session operations are further scoped after handshake: a client cannot claim an already-connected window ID, attach another window's sessions, request snapshots for unattached sessions, or close a different window.

## Agent Control Request Family

The local agent control surface is an additive, one-shot request/reply family on the existing Unix socket, with explicit negotiation for the long-lived client frames it can trigger.

### Requests, replies, and capability gates

One `ClientMessage::AgentRequest(AgentRequest)` carries every control-surface operation and a terminal `ServerMessage::AgentResponse(AgentResponse)` carries its correlated result.

Requests that opt into `progress_ack` and can wait receive one preceding
`ServerMessage::AgentRequestAccepted { request_id }` frame.

[[crates/scribe-common/src/agent.rs#AgentRequest]] defines `World`, `Siblings`, `ReadScreen`, `DispatchAction`, `WriteInput`, and `Capabilities`. Each request includes a client-generated `request_id`, a caller-supplied `agent_label`, optional `origin_session_id`, and serde-defaulted `progress_ack`; the origin orients `Siblings` and `is_caller` only and is not authentication. The opt-in field lets a new CLI distinguish a live prompt/action wait from an old server that sends no first frame. `Capabilities` is always answerable and reports surface version 1 plus the live mode for every supported capability.

The policy axes are read metadata, read content, dispatch action, dispatch destructive action, and write input. The action mapping is exhaustive, so a future `AutomationAction` cannot silently inherit the non-destructive gate. Typed errors use stable snake-case codes through the CLI: `denied`, `prompt_timeout`, `not_found`, `ambiguous_target`, `unsupported`, `too_large`, `busy`, `version_mismatch`, `action_failed`, and `internal`.

### Prompt, activity, and action completion frames

Five additive exchanges connect a one-shot caller to the long-lived GPUI client without turning the agent socket into a persistent session.

`ServerMessage::AgentRequestAccepted { request_id }` is emitted only on the transient caller connection before opt-in requests that can park for consent or wait for foreground action completion. It is never sent to the GPUI client; a CLI waits 3 seconds only for this first liveness frame, then applies its completion backstop.

`ServerMessage::AgentPromptRequest` names the prompt id, caller-supplied label, capability, and target, plus a serde-defaulted [[crates/scribe-common/src/protocol.rs#AgentPromptContext]] of display-only origin title, cwd and task label and one human target description. The context is resolved server-side at send time and never enters the prompt key; an older server omits it and every field decodes absent. The capable local client answers with `ClientMessage::AgentPromptResponse` using the shared four-way `ClipboardDecision`, preserving allow/deny once and always semantics.

`ServerMessage::AgentPromptDismiss { prompt_id }` withdraws a prompt that can no longer be answered. It is broadcast to every capable local window rather than tracked per window, so a client ignores an id it never showed; the receiving client drops a parked prompt or closes the displayed dialog without sending a decision.

`ServerMessage::AgentActivity { session_id, active }` carries server-owned lease edges for tab visibility; the active edge of a lease still held is sent again after each `SessionList`, so a reconnected window does not wait for the next one ([[server#Server#Agent API#Activity leases]]). `ServerMessage::RunActionCorrelated` carries an action and correlation id; after foreground execution the target client sends `ClientMessage::ActionCompleted` with `Completed` or `Failed` plus an optional created session id. Existing `RunAction` and `ActionDispatched` semantics remain unchanged.

### Negotiation and compatibility

`Hello.agent_api` and `Welcome.agent_api` default to `false`, matching the existing capability-bit compatibility pattern.

A new server sends prompt and activity frames only to participants that advertised the bit, so an older client's exhaustive `ServerMessage` match never sees an unknown top-level variant. An old Hello or Welcome decodes as incapable, while old schemas ignore the new named MessagePack field.

`AgentRequest` is a local transient first frame: it registers no window and receives at most one terminal reply. The remote handshake and authorization paths do not expose this request family. Same-UID socket admission remains the transport boundary; agent capability policy constrains cooperative use of this supported surface and is not a sandbox against other same-UID raw IPC callers.

`World` and `Siblings` negotiate `ai_background_wait` on the request itself because one-shot callers never send `Hello`. Missing or false means their snapshot reports `WaitingForBackground` as `Processing`; current CLI requests set it true. Old servers ignore the additive field. The agent dispatcher downgrades before response sizing and audit logging, using the same [[crates/scribe-common/src/ai_state.rs#AiState#make_background_wait_compatible|state conversion]] as local client frames. Retained session state is unchanged. See [[test#Agent Control Surface#Background wait snapshot compatibility]].

## Client Messages

Messages sent from the UI client to the server, defined in [[crates/scribe-common/src/protocol.rs#ClientMessage]].

### Session Lifecycle

`CreateSession` spawns a new PTY with optional workspace, split direction, working directory, dimensions, command, environment-envelope id, structured AI launch intent, and structured shell-tool intent.

Its `ai_launch: Option<AiLaunchSpec>` carries provider, `New`/`Resume` mode, and optional conversation id. The field defaults to `None` when absent. AI creates send it with `command: None`; the server builds the host-shell command. Custom launches keep using `command` with `ai_launch: None`.

`CloseSession` terminates a session. `CloseWindow` closes all sessions in a window and is acknowledged with `WindowClosed` before the client exits. The client also uses `CloseWindow` when a session exit leaves the window with no panes so the empty window is removed from persisted state before it exits. `QuitAll` broadcasts a shutdown request to every connected client of this machine, including the sender. A remote desktop is not asked to exit with it ([[server#Remote Control#Sharing#When the owning machine's view goes]]).

`resume_program: Option<ResumeProgram>` replays a program's own resume command (OSC 7577): an argv and an optional directory. It is additive and omitted when absent. The server runs it only under `terminal.program_resume` and ignores every other launch field beside it; see [[server#Server#Program Resume#Running a resume command]]. From a remote peer it is refused and the pane starts a plain shell.

#### Structured AI launch survives MessagePack

A named-MessagePack `CreateSession` round-trip preserves structured AI fields while its generic `command` field remains empty.

#### Missing structured AI launch defaults safely

A legacy named-MessagePack `CreateSession` frame with no `ai_launch` field decodes it as `None`. The same `#[serde(default)]` covers `shell_tool`.

#### Launch-only tool intent

`shell_tool: Option<ShellTool>` names a CLI the tab runs after its shell's startup files, with no AI semantics attached.

[[crates/scribe-common/src/protocol.rs#ShellTool]] is deliberately not an [[crates/scribe-common/src/ai_state.rs#AiProvider]]: a launch-only tool has no hook channel, no conversation and no resume mode, so it is never tracked as AI chrome. The wire carries the variant, not a binary name, so the server's shell command string can never be composed from client-supplied text — see [[server#Server#Sessions#Session Creation#Tool tabs are plain tabs that run through their shell]]. Normal clients send it with `command: None`; the server still normalizes malformed mixed requests as `ai_launch > shell_tool > command` before resolving either the executable or argv.

`SessionInfo.shell_tool` carries the same typed identity back on a warm list response. It defaults to `None` for older servers, and lets a new client process reconstruct the launch record without guessing from the running command.

#### Launch-only tool intent survives MessagePack

A named-MessagePack `CreateSession` round-trip preserves `shell_tool` while `command` and `ai_launch` both stay empty.

### Terminal I/O

`KeyInput` sends raw bytes to a session's PTY master, capped at 4 KiB per message. `Resize` updates terminal dimensions and triggers `TIOCSWINSZ`. `FocusChanged` sends CSI focus events when DECSET 1004 is active.

Keyboard-originated `KeyInput` messages also carry a dismissal bit so the server can clear persisted attention states before the next reconnect.

The client chunks large pastes into multiple `KeyInput` messages to fit the 4 KiB limit, placing bracketed-paste start/end markers on the first and last chunks only and blanking control characters between them ([[common#Bracketed Paste Text]]).

`AgentRequest::WriteInput` is the typed, one-shot agent counterpart: `text` is a UTF-8 `String`, `submit` is explicit, and the server applies `agent_api.max_input_bytes` before any capability prompt. A successful `AgentPayload::WriteInput` means the complete text — plus one carriage return only when requested — finished writing to the named live PTY. Missing sessions return `AgentError::NotFound`; PTY write failures return `AgentError::ActionFailed`.

`SearchRequest` runs find-in-scrollback against the attached session's current snapshot and returns row/column spans; the client sends it once its query settles rather than per keystroke, and the server reuses one snapshot across a burst of them (see [[server#Sessions#Find Snapshot Reuse]]). `SearchClosed` names the session whose find overlay closed, releasing that snapshot — advisory, since the session's next output drops it anyway. `ScrollRequest` asks the server for a snapshot rendered at a specific display offset without mutating the live session state.

### Subscription

`Subscribe` registers for output from attached session IDs (max 256). `RequestSnapshot` fetches a single attached session's full screen state.

`AttachSessions` reattaches to detached sessions with dimensions when those sessions are unowned or already belong to the caller's window. Per-session metadata (title, CWD, shell basename, session context, git branch, AI state) rides on the preceding `SessionList`/`SessionInfo` response, and per-workspace metadata (names, accent colors) rides on `SessionList::workspaces`, so the attach reply is just `SessionCreated` + [[protocol#Server Messages#Terminal Output#SessionReplay]] per session with no additional fan-out.

### Workspace Management

`CreateWorkspace` creates a new workspace with the next accent color. `ReportWorkspaceTree` sends the client's current split layout to the server for persistence.

The reported tree's [[crates/scribe-common/src/protocol/tree.rs#WorkspaceTreeNode]] `Leaf` carries per-workspace tab ordering (`session_ids`), per-tab pane layouts (`pane_trees`), and the per-workspace active tab index (`active_tab_index`). Accent colors and names still travel separately in `WorkspaceListEntry` / `WorkspaceNamed`. The active tab index is `#[serde(default)]` so a pre-active-tab-aware handoff envelope degrades to 0 (last-active-tab is then re-asserted on the next client report).

`WorkspaceTreeNode` also owns pure operations shared by later client and server callers: `extract_workspace` and `insert_workspace_at_edge` re-equalize split ratios by descendant leaf count, while `swap_workspaces` exchanges leaves without changing any ratio or tree shape. [[crates/scribe-common/src/protocol/tree.rs#workspace_tree_contains]] is the shared any-match existence walk — unlike the first-match `workspace_tree_leaf`, a duplicate leaf cannot blind it — and the server's tab-subtree traversals descend by it rather than a private finder of their own. [[crates/scribe-common/src/protocol/tree.rs#active_tab_index_after_departure]] applies the same per-region departure selection after a client tab exit/re-file or a server tab-subtree removal: it preserves a valid shown tab by identity, otherwise selects the departed slot (successor then predecessor), and clamps malformed reported active indices to that surviving slot. Extracting the sole leaf returns the typed `WorkspaceTreeError::SoleWorkspace` refusal.

The leaf's tab conventions are written once, as inherent methods in [[crates/scribe-common/src/workspace_tree.rs]], so no walker on either side of the socket restates them. The wire shape is untouched: the types and their serde stay in `protocol/tree.rs`, re-exported from `scribe_common::protocol`.

A [[crates/scribe-common/src/workspace_tree.rs#WorkspaceLeaf]] view yields its tabs as [[crates/scribe-common/src/workspace_tree.rs#WireTab]]s, which hides that `pane_trees` may be shorter than `session_ids`, and reads the active tab with an out-of-range index clamped. [[crates/scribe-common/src/workspace_tree.rs#WorkspaceLeafMut]] takes and inserts a tab while keeping the two lists parallel and the active index maintained; a taken tab names every session that moves with it once, the tab's own first when its tree does not name it. [[crates/scribe-common/src/workspace_tree.rs#PaneTreeNode#into_stored]] is the rule that a single-pane tab is stored as `None`. [[crates/scribe-common/src/workspace_tree.rs#PaneTreeNode#fold]] and [[crates/scribe-common/src/workspace_tree.rs#WorkspaceTreeNode#fold]] own the collapse of a split with one surviving side, for a pruned wire tree and for a lowering to another type alike. A workspace id can name several leaves: `leaf` and `leaf_mut` are first-match, and an any-match question walks `leaves`. The client's reconnect pruning and adoption (`pane_shell.rs`), the server's tab moves and tab lookups (`workspace_manager.rs`) and the mobile picker's layout (`ipc_server/session_layout.rs`) all go through these.

### Workspace transfer

`TransferWorkspace { transfer_id, workspace_id, target_window_id }` requests
one atomic transfer using ids only. `transfer_id` is client-minted and the
matching [[protocol#Server Messages#Workspace transfer]] reply repeats it; the
server derives all tree changes from authoritative state.

The exchange is capability-gated by `Hello.workspace_transfer` and
`Welcome.workspace_transfer`. Both fields serde-default to `false`, so old
local peers neither offer nor accept the additive frames. A client must wait
for a true `Welcome` bit before sending a transfer request.

`TransferTab { transfer_id, workspace_id, tab_session_id, target_window_id }`
tears one complete tab subtree out into a freshly claimed target window and
shares the same [[protocol#Server Messages#Workspace transfer]]
`WorkspaceTransferResult` reply, gate, and idempotency ledger. When the named
tab is the sole tab of its workspace the moved workspace keeps its identity,
name, and accent; otherwise the server mints a fresh workspace for the tab and
derives its name from the moved root session's CWD. It is gated by the separate
`tab_transfer` capability (below), not `workspace_transfer`.

### Workspace move

`MoveWorkspace` requests one atomic move into an existing destination window
using IDs only.

It carries `move_id`, source and target window/workspace IDs, and an `operation`
of `InsertAtEdge { edge: WorkspaceTreeEdge }`, `Swap`, or `MoveTab {
tab_session_id, target_index }`; no client workspace tree is accepted. The tab
form transfers the complete server-held parallel tab/pane payload rather than
emitting one `MoveSession` per pane, and the destination leaf always activates
the moved tab at `target_index`. A same-window `MoveTab` needs only
`workspace_move`; a `MoveTab` whose `target_window_id` is a different window is
a cross-window transfer that additionally requires the `tab_transfer`
capability (below). The matching [[protocol#Server Messages#Workspace move]]
reply repeats the client-minted `move_id`.

The server's idempotency ledger outlives clients and rides upgrades, so the
client mints each id at random
([[crates/scribe-client/src/main.rs#next_workspace_move_id]]) and the server
replays a recorded result only when the retried request matches the one it
recorded ([[server#Workspace Transfer#Transfer gate and ledger]]). Either
alone fixes the failure both guard against: a per-process counter starting at
1 collided with an earlier client's moves, and every drag after a client
restart was answered `Moved` while nothing moved.

The exchange is independently gated by `Hello.workspace_move` and
`Welcome.workspace_move`. Both fields serde-default to `false`, so current
peers advertise no support until the server transaction and client UI land;
phase-1 `workspace_transfer` remains independent.

### Automation

Window automation messages let the CLI inspect windows and ask a connected client to execute the same actions exposed by keyboard shortcuts and the command palette.

`ListWindows` returns every connected window with its ID, session count, and connection status, plus the feature-013 workspace names and remote-controller identity per window ([[protocol#Remote Protocol#Window Context Fields]]). A local CLI sends it as a one-shot pre-`Hello` request, so enumeration never registers an ephemeral window. Remote pre-`Hello` rules remain unchanged.

`DispatchAction` carries an [[crates/scribe-common/src/protocol.rs#AutomationAction]] value such as settings, find, new tab, split, close, new window, profile switch, or focus session. A local pre-`Hello` CLI request may name any connected target; when omitted, dispatch succeeds only if exactly one window is connected. It receives `ActionDispatched` or a typed `Error` and registers no window. A post-`Hello` client remains restricted to its own window and must still belong to it: its controller, or any participant of a shared window, which is how a guest offers an action to the window's owner. A connection that lost the window to a takeover gets an `Error` and the action is not forwarded. Remote pre-`Hello` dispatch remains refused.

### Connection

`Hello` is the first message sent, carrying an optional window ID plus additive capability fields such as `clipboard_gating`, `agent_api`, the workspace and tab transfer bits, and `ai_background_wait`. The server answers with [[protocol#Server Messages]] `Welcome`.

Both sides default missing capability fields to `false`. When `program_resume` is false, the server withholds `ResumeProgramChanged`, a variant an older client cannot decode. The field is not written when false, so a `Hello` that does not announce it keeps its pinned bytes, and it is never honoured for a remote connection. When `lan_approval_dismiss` is false, the server does not send that window the local-only `LanApprovalDismiss` withdrawal of an answered or timed-out device-approval prompt. When either clipboard field is false, the server treats sessions in that window as headless for OSC 52 prompt and bridge purposes. When `agent_api` is false, the server sends no agent prompt or activity frame to that participant; see [[protocol#Agent Control Request Family#Negotiation and compatibility]]. When `workspace_transfer` or `workspace_move` is false, no frame from that transaction family is sent. `tab_transfer` (serde-default `false`, placed directly after `workspace_move` on both `Hello` and `Welcome`) additionally gates cross-window `MoveWorkspace { operation: MoveTab, .. }` and `TransferTab`; a participant lacking it is refused `CapabilityAbsent`. When `ai_background_wait` is false, `AiStateChanged` and `SessionList` report `WaitingForBackground` as `Processing`, which an older client can decode and which never raises a notification; see [[test#Test Harness#Pi Provider Compatibility#Background wait compatibility]].

`ClientMessage::bare_hello` and `ServerMessage::bare_welcome` build the frame with every such field at its missing-key value. Harnesses and tests start from one and set only the fields they exercise, so a new capability does not touch them. The desktop client's `Hello`, the server's `Welcome`, the server's capability reader and the golden wire fixture name every field instead, so a new field stops the build there until it is decided. Unit tests pin the named-map bytes of a fully populated and a bare frame of each kind.

`Hello.protocol_generation` and `Welcome.protocol_generation` announce the sender's build; see [[protocol#Protocol#Local Compatibility Shims#Build identity]].

If the requested window ID is already connected, the server assigns another unconnected window or a fresh ID instead of replacing the existing owner. The check and the registration are performed atomically inside [[crates/scribe-server/src/ipc_server.rs#claim_window]] while holding a single `connected_clients` write lock. A previous read-then-write split was a TOCTOU race: the concurrent-reconnect burst that a server upgrade or client relaunch triggers let two `Hello`s for the same window both observe it unconnected and both register, leaving two live clients bound to one window ID (which then fought, respawned, and churned the session).

Feature 013 adds a `takeover: bool` to `Hello` (serde-default `false`): a remote client can explicitly claim a connected window and displace its controller, and the same flag reclaims a displaced window from the other side. Local clients never set it, so this paragraph's assign-different-window behavior is exactly the `takeover = false` case — see [[protocol#Remote Protocol#Takeover]].

Transient actions are an exception: the [[server#Server#Updater#Manual Check]] path lets a non-client process (the standalone settings window) open `server.sock`, send `CheckForUpdates` as the first and only message, read back a single `UpdateCheckResult`, and disconnect — never registering as a connected client and never receiving a `Welcome`.

### Clipboard Variants

Two additive variants drive the OSC 52 gating reply path (spec 010 C3 / [[server#Sessions#Clipboard Gating]]).

`ClipboardPromptResponse { request_id, decision }` echoes the `PromptId` from the matching `ServerMessage::ClipboardPromptRequest` together with a [[crates/scribe-common/src/protocol.rs#ClipboardDecision]] (`AllowOnce` / `DenyOnce` and, in later waves, `AlwaysAllow` / `AlwaysDeny`). The server matches the id against the session's parked prompt and replays the deferred OSC 52 op against the bridge or PTY reply as appropriate.

`ClipboardBridgeReadReply { request_id, payload }` carries the host clipboard content for an allowed OSC 52 read. `payload` is a `Result<String, BridgeError>`; `Err(_)` collapses onto an empty OSC 52 reply per UX-002 so PTY-side programs never observe a distinct error state.

### CI Run State

CI run messages carry server-owned state while keeping dismissal local to an authorized owning client.

`Hello.ci_run_bar` advertises support for the additive CI server message. `DismissCiRun { repo_root, head_sha }` asks the server to hide only that tracked head; the server rejects local and remote viewers, incapable senders, and roots absent from the owner's window.

`SetCiRunDetailsInterest { repo_root, head_sha, interested }` opens or closes
job-detail demand for one visible head. It carries no token or credential, and
the server accepts it from capable owning and read-only participants whose
window contains the root; a close remains valid after the root moves so stale
demand can always be stopped.

#### Backward-compatible negotiation

A named-MessagePack `Hello` without `ci_run_bar` decodes it as `false`, preventing a new server from sending an unknown top-level variant to an old local client.

#### Dismiss message round trip

Named MessagePack preserves the repository root and head SHA carried by `DismissCiRun`.

#### Detail-interest message round trip

Named MessagePack preserves the repository root, head SHA, and open/closed
state carried by `SetCiRunDetailsInterest`.

### Beads issue detail

`RequestBeadsIssueDetail` asks for one uncached, workspace-scoped issue record without exposing `bd` arguments to the client.

The matching `BeadsIssueDetail` server message repeats the workspace and issue
ids so clients can reject a stale reply. Its optional detail distinguishes a
vanished issue from a successful read.

[[crates/scribe-common/src/protocol/beads.rs#BeadsIssueDetail]] carries the complete
bounded record: text fields, labels, people, lifecycle dates, related issues,
the newest 50 comments and hidden count, plus the server-selected queue and
[[crates/scribe-common/src/protocol/beads.rs#BeadsIssueQueueBasis|selection basis]].
The optional parent-epic title comes from the same response's `parent-child`
dependency, so rendering the panel head needs no additional `bd` process.
Timestamps stay as the ISO-8601 text returned by `bd`; the protocol does not
need another date parser to preserve them.

#### Named MessagePack round trip

Named MessagePack preserves request correlation, every detail field, queue basis, related issues, comments, hidden count, and the explicit not-found response.

### Beads epic graph

`RequestBeadsEpicGraph` asks for one epic's dependency graph so the board can
swap its strip into the Flow rendering.

It is bounded separately from the board snapshot: the board caps each queue,
which would silently hole an epic whose closed members fall past the cap, so the
graph is assembled from its own epic-scoped pass.

[[crates/scribe-common/src/protocol/beads.rs#BeadsEpicGraph]] carries the epic's id
and title, its closed/total tally for the band, its
[[crates/scribe-common/src/protocol/beads.rs#BeadsGraphNode|nodes]] and its
[[crates/scribe-common/src/protocol/beads.rs#BeadsGraphEdge|edges]]. Edges are `blocks`
only — `parent-child` defines epic membership, not adjacency — and satisfied
edges whose blocker already closed are included, so the graph shows what a node
waited on rather than only what still blocks it. A node carries just what the
compact Flow node paints; everything else stays with the existing detail read.

There is deliberately no `truncated` flag. An epic over the bound is refused
outright rather than served partial, which is what stops the opened card from
being cut out of its own graph.

The reply is
[[crates/scribe-common/src/protocol/beads.rs#BeadsEpicGraphOutcome]], typed rather
than an `Option` so a refusal carries its reason: `Graph` for an admitted
graph, `NoGraph` with a
[[crates/scribe-common/src/protocol/beads.rs#BeadsEpicGraphRefusal|reason]]
(no-epic, cycle, disconnected, external blocker, too-large) for a deliberate
refusal, and `Unavailable` for a failed read. The client renders none of the
reasons — every non-`Graph` outcome means the board stays in Lanes — but the
server logs it so an epic that never opens stays diagnosable.

#### Named MessagePack round trip

Named MessagePack preserves request correlation, every graph field including a
satisfied edge and an absent assignee, all five refusal reasons, and the
unavailable message.

#### Parent epic id defaults safely

`BeadsBoardItem.parent_epic_id` carries the id the existing display name is
derived from, and decides Flow eligibility client-side.

A card with no parent epic has no graph to open. An older snapshot omitting the
field decodes it as `None`, which reads as "not eligible" and keeps that card in
Lanes.

A card synthesized from a detail read cannot state eligibility: the detail
response resolves the parent epic to a title and never carries its id, so
`card_from_detail` leaves the field `None` and eligibility is read from the
board snapshot's own card.

#### Board item age defaults safely

`BeadsBoardItem.updated_at` carries the same `bd`-supplied ISO-8601 timestamp
the Flow graph node already carries, kept verbatim.

The server parses it only as a JSON string field, never into a structured
time, so a malformed tracker timestamp cannot make the board unavailable. The
client owns turning it into the A2 relative-age column, without a date
library.

An older snapshot omitting the field decodes it as an empty string, which
reads as no known age rather than refusing the read. `card_from_detail`
populates it from the freshly read `BeadsIssueDetail.updated_at`, so a card
resynthesized mid-navigation keeps a real age instead of blanking it until the
next board refresh.

### Beads issue writes

`BeadsIssueWrite` carries one workspace-scoped, issue-scoped mutation without exposing `bd` arguments to the client.

[[crates/scribe-common/src/protocol/beads.rs#BeadsIssueWrite]] defines all 14 verbs:
six text fields, priority, type, labels, status with optional defer clearing,
claim, close, undo, and comment addition.
[[crates/scribe-common/src/protocol/beads.rs#BeadsIssueWriteGuards]] carries optional
fresh-read status and assignee preconditions separately from the verb.

A mutation requires `expected_project_root` to match the authorized region's
selected project at admission. The server compares the path but opens only its
own resolved root. Missing guards (including legacy requests), mismatches, and
regions without a selected project return `PreconditionFailed` without running
`bd`. Foreign workspaces, remote peers and non-owning or shared connections
receive no write result.

`BeadsIssueWriteResult.project_root` echoes the **requested** root, including
on refusal; it never reveals a newly selected project. An admitted write still
returns its outcome to the original local owner after a project switch. The
server rechecks the writer's ownership at enqueue and never redirects the
result to a replacement writer. Clients correlate by workspace, issue and
project; a result for a retired project must not update a new one. Both path
fields are optional on the named MessagePack wire so older peers can omit or
ignore them. A result without a root does not establish project correlation.

The correlated
[[crates/scribe-common/src/protocol/beads.rs#BeadsIssueWriteResult]] returns
`Applied` with a generation, `PreconditionFailed`, or `Failed` with a
displayable reason and a `timed_out` flag. [[server#Server#Beads issue writes]] owns authorization,
guarded argv execution, generation fencing, and post-commit publication;
[[client#Client#Beads Board CLI Data Source#Guarded issue writes]] owns intent
construction and authoritative repaint.

#### Named MessagePack round trip

Named MessagePack tests cover all 14 verbs, optional status and assignee guards, and present or omitted project paths. For every result state, a legacy decoder must ignore the echoed root and a current decoder must accept a legacy reply with no root.

#### Typed write timeout

`Failed.timed_out` is true only when the server killed `bd` at its write deadline, so the change may still have landed.

It replaces a contract that lived in wording: the client used to recognise that case by finding "timed out" in the free-text reason. The field is additive on the named MessagePack wire — `#[serde(default)]`, and left off unless true — so an older client skips the extra key and still sees the unchanged reason text, and an older server's reply decodes as `false`. The test pins both directions and that every other result is byte-identical to the legacy encoding.

### Configuration

`ConfigReloaded` notifies the server that the config file has changed, triggering scrollback limit, shell integration, and workspace-root updates across live sessions.

The server acts on it only from a local connection: the file it re-reads is its own, so a remote window's announcement about another machine's file is dropped.

### Update Control

`TriggerUpdate` confirms a download. `DismissUpdate` suppresses the notification for the current version. `CheckForUpdates` requests an immediate update check.

The check is answered with a single `UpdateCheckResult` on the same connection. It can be sent as the very first message on a transient connection (the settings window's "Check Now" path) or after a `Hello` on a registered client connection.

### List Releases

`ListReleases` requests a snapshot of the GitHub releases cache backing the [[settings#Releases]] panel. It carries no payload and is answered by a single [[protocol#Server Messages#Release List]] on the same connection.

The server reads the cache via [[server#Releases#Release Catalog]]. The message is sent on first Releases-tab activation when the JS-side cache is empty and again on explicit Retry / Refresh from the failure / stale sub-views, riding the same one-shot transient connection pattern as `CheckForUpdates`.

## Server Messages

Messages sent from the server to clients, defined in [[crates/scribe-common/src/protocol.rs#ServerMessage]].

### Terminal Output

`PtyOutput` carries raw PTY bytes. `SessionReplay` delivers a zstd-compressed ANSI rebuild on reattach. `ScreenSnapshot` is kept for tooling (`RequestSnapshot`, scribe-cli, scribe-test) that needs the per-cell grid.

`TrimScrollback` prunes a client's history back to the current AI redraw epoch baseline before a redraw when suppressed ED 3 clears would otherwise stack duplicate inline transcript frames into scrollback.

`ScrollBottom` remains a named MessagePack variant for old-server decoding, but the current server never synthesizes it for suppressed AI ED 3. A client receiving the legacy frame preserves a nonzero display offset rather than moving a viewport the user is reading.

#### SessionReplay

Unified primitive for rebuilding a client's Term on reattach, defined in [[crates/scribe-common/src/screen_replay.rs#SessionReplay]].

Carries cols, rows, scrollback rows, cursor position/style/visibility, alt-screen flag, and a zstd-compressed ANSI byte stream. New streams begin with RIS and reconstruct captured screen/mode state; clients conditionally add RIS for old-server payloads, then feed either form through VTE. The same primitive serves hot-reload handoff and client reattach.

The `scribe-test` daemon implements that same receiving half rather than skipping the frame, so e2e assertions can observe replay content and its position in a session's frame order instead of inferring the attach path from `RequestSnapshot` (see [[lat.md/test#Test Harness#Replay Observation]]).

A replay's position in the stream is load-bearing: everything the server sent ahead of it is already folded into the state it carries, and everything behind it is a delta on that state. The GPUI client therefore applies it as a burst boundary of its own rather than as output — never folded into the committed frame on either side of it — which is what keeps a reattach from landing inside an unterminated synchronized update (see [[client#GPUI Client Spike#Sync Frame Queueing#Rebuild burst boundary]]).

`SearchResults` pairs with `SearchRequest` and returns absolute grid spans for the current query so the client can highlight and jump between matches without replaying search locally.

### Session Events

`SessionCreated` confirms a new session with its workspace and shell basename. `SessionExited` reports how a session's child died. `Bell` forwards BEL characters, exactly one frame per BEL byte.

`SessionExited` carries the wait status the server's child-exit watcher observed: `exit_code` for a normal exit, `signal` for a signal termination. They are separate additive fields rather than one overloaded number, so a `SIGKILL` is never mistaken for an exit status and an older sender that omits `signal` still decodes. Both are absent when no status could be observed — an explicit `CloseSession`/`CloseWindow`, or a handoff-inherited session whose child predates the running server process.

#### Create answers name their request

A `CreateSession` is answered by name: `SessionCreated.create_launch_id` and `Error.create_launch_id` echo the `env_envelope_id` the request carried.

`CreateSession` has no request id of its own, but every desktop create already carries a launch id minted for that one request. [[crates/scribe-server/src/ipc_server.rs#announce_created_session]] echoes it on the genuine create answer and [[crates/scribe-server/src/ipc_server.rs#refuse_create]] on each refusal in [[crates/scribe-server/src/ipc_server.rs#handle_create_session]]. [[crates/scribe-server/src/ipc_server.rs#admit_created_session]] does the same when registration refuses: the window or its workspace was lost while the shell was starting, or an upgrade began ([[server#Server#Handoff#Creates during a handoff]]). So does the dispatcher for every create, named or not, from a connection that has already lost the window. So the client pairs the answer with the request that asked rather than with whichever request is oldest, and a refusal retires exactly one request. See [[client#GPUI Client Spike#Session Lifecycle#Create answers are matched by launch id]].

Both fields are additive on the named MessagePack wire: `#[serde(default)]`, and left off when absent, so a frame that names nothing is byte-identical to the old encoding. That is every `SessionCreated` acknowledging an `AttachSessions`, every other `Error`, a request that named no id (the CLI, the test harness), and every remote connection, whose id the server clears before the handler sees it ([[protocol#Server Messages#Launch identity is local-only]]). An older client skips the extra key; an older server's answer decodes as "names nothing" and the client falls back to arrival order. No capability bit is needed because the echo is self-describing. `create_launch_id_echo_is_additive_in_both_directions` in [[crates/scribe-common/src/protocol.rs]] pins both directions and the byte identity; `a_create_answer_and_a_create_refusal_name_the_request_they_answer` in [[crates/scribe-server/src/ipc_server.rs]] pins the server half, including that the attach acknowledgement of a session created under a launch id names nothing.

`CreateWorkspace` is still answered by arrival order: it is a unit variant, so it cannot carry an id without a non-additive wire change, and the server never refuses it.

### Metadata

`AiStateChanged` and `AiStateCleared` report AI process state from OSC 1337. `CwdChanged` identifies one session and its working directory. `WorkspaceNamed` identifies a region and the project selected by its shown tab.

A live directory report reaches each attached viewer once. After `Welcome`, participants in the owning window also receive directory reports for dormant tabs and any resulting region rename, without subscribing to PTY output. A `Subscribe` request still requires an attached session and replays a cached directory only to the requester. See [[server#Server#Sessions#CWD Change Suppression]] and [[server#Server#Workspaces#CWD Fallback Detection]].

`ResumeProgramChanged` carries the command that would bring a session's program back, or `None` once there is none: the program sent `clear`, exited, or the server refused to run a replayed command. It is sent only to local clients that set `Hello.program_resume`, and `SessionInfo.resume_program` carries the same value on a local list reply. See [[server#Server#Program Resume#Records and their owners]].

`TitleChanged` reports OSC 0/2 window titles; `IconTitleChanged` reports OSC 0/1 icon titles. Each source resets with an empty payload, and semicolons after the selector remain title text. `SessionContextChanged` reports shell-emitted remote-host and tmux metadata from OSC 1337 `ScribeContext`. `TaskLabelChanged` and `TaskLabelCleared` report provider task-label channels used for tab naming, while legacy Codex task-label messages remain accepted for compatibility. `GitBranch` reports the detected git branch for a session's CWD. `PromptReceived` carries the session ID, AI provider, and submitted prompt text for display in the prompt bar UI.

### Focused Beads issue

`IssueFocused { session_id, issue_id }` reports a live agent's exact current
Beads issue. `Some` binds it; `None` clears it.

It is not an assignee lookup and carries no provider name, so every adapter can
report the same relationship without coupling the wire to Pi, Claude Code, or
Codex. The server emits it only to the local owner of an unshared
`SingleController` window — the same boundary as Flow graph admission. Remote
and shared participants receive neither the binding nor its clear, so liveness
is local observation rather than shared session metadata.

Both ends are live: [[server#Server#Hook Channel#Focused issue events]] binds
the issue an adapter observed, and
[[client#Client#Beads Flow Layout Engine#Reading liveness from a node]] paints
it. Older clients ignore this additive variant, so a peer that never handles it
simply shows no halo.

#### Named MessagePack round trip

The protocol test preserves both `Some(issue_id)` and `None`, making set and
clear one frame shape rather than two teardown paths.

### Connection

`Welcome` responds to Hello with the assigned window ID and a list of other unconnected windows that have sessions. `WindowClosed` and `QuitRequested` are shutdown acknowledgments.

`Welcome.clipboard_gating: bool` advertises the server's OSC 52 gating capability, while `Welcome.agent_api: bool` confirms support for agent prompt and activity frames. Both default to false when absent; see [[protocol#Client Messages#Connection]] and [[protocol#Agent Control Request Family#Negotiation and compatibility]].

#### Config fallback notice

`Welcome.config_fallback: Option<String>` is set only while the server runs on its fail-closed config fallback (see [[server#Configuration#Startup fallback]]): one sanitized line saying why `config.toml` was not applied.

It is additive on the named MessagePack wire, `#[serde(default)]` and left off when absent, so a `Welcome` without it is byte-identical to an older server's and an older client ignores one that carries it. Only a local connection is sent it. There is no frame for "the fallback ended": a `Welcome` that lacks the field says so to a client that reconnects, and a client already connected clears its notice when its own reload of the same file succeeds. The client parks it in its connection-scoped state and shows it as a status-bar warning (see [[client#GPUI Client Spike#Session Lifecycle#Connection-scoped state]]).

#### Beads detail capability defaults safely

`Welcome.beads_detail` advertises support independently from the board snapshot and typed write verbs. The server enables it only for a local owner on an unshared window.

Remote, shared, viewer, displaced, and foreign-root requests are rejected. An
older server omitting the field decodes it as `false`, so the client keeps the
existing read-only board. The client latches the bit before accepting card
opens and clears any open panel if a later `Welcome` removes the capability.

#### Beads write capability defaults safely

`Welcome.beads_write` advertises typed write support independently from `beads_detail` and defaults to `false` when absent.

A detail-capable server may therefore keep edits inert. It advertises writes
only to the local `SingleController` owner and only when
[[crates/scribe-server/src/beads_board.rs#BeadsBoardCache#write_available]] finds
an executable `bd` on PATH or a standard user install path. Shared and remote
participants stay read-only regardless of executable availability.

The protocol test linked to this section pins defaulting and the two capability
fields' independent wire shape.

#### Beads flow capability defaults safely

`Welcome.beads_flow` advertises the additive epic-graph request behind the Flow
view, independently from both `beads_detail` and `beads_write` and defaulting to
`false` when absent.

The three bits are genuinely orthogonal: a server may serve cards without
serving graphs, and the test linked to this section pins every combination
rather than only the pairs. A server omitting the field leaves the client in the
Lanes rendering, so an older peer never negotiates a view it cannot ask for.

Only the bootstrap client (launched without `--window-id`) spawns child processes for the other windows in `Welcome`; children ignore the list to prevent fan-out duplication where racing siblings each spawn redundant processes for windows not yet registered in `connected_clients`.

### Workspace transfer

`WorkspaceTransferResult { transfer_id, result }` acknowledges a
`TransferWorkspace` request as either `Transferred` or `Refused { reason }`.

`WorkspaceTransferRefusal` distinguishes unknown workspaces, a source-window
ownership mismatch, missing window control, absent capability, a sole
workspace, target-window-id collision, a handoff already in progress, and
`EnvironmentRebindFailed` when the pre-commit env DEK/envelope staging cannot
complete. Env failure is never reported as generic `ServerMessage::Error`; it
is a typed refusal and the source state stays byte-identical.

The named-MessagePack protocol test round-trips the request, success, and
every refusal. Its old-peer schemas omit `workspace_transfer` and decode as
false; those schemas also decode new messages while ignoring the added field.

### Workspace move

`WorkspaceMoveResult { move_id, result }` acknowledges a `MoveWorkspace`
request as either `Moved` or `Refused { reason }`.

`WorkspaceMoveRefusal` distinguishes unknown or foreign source workspaces,
unavailable target window or workspace, absent source or target window control,
absent capability, handoff, and pre-commit environment rebind failure. The
named-MessagePack tests and fixtures round-trip edge insertion, swap, and
tab-subtree requests plus correlated results; old peer schemas omit
`workspace_move` and default it to false in both handshake directions. The
network-isolated workspace-transfer fixture also decodes an old `Welcome` and
proves a legacy `MoveWorkspace` is refused before either tree can mutate.

### Clipboard Variants

Three additive variants drive the OSC 52 gating + host clipboard bridge (spec 010 C2 / [[server#Sessions#Clipboard Gating]]).

`ClipboardPromptRequest { session_id, request_id, op, selection, preview }` asks the user to confirm an OSC 52 read or write before the server honours it. `preview` is `Some` only for `op = Write` (head-and-tail truncated payload per FR-006); reads carry no preview. The client renders a [[client#URL Detection#Clipboard Dialog]] and replies with `ClientMessage::ClipboardPromptResponse` carrying the same `request_id`.

`ClipboardBridgeWrite { session_id, selection, payload }` forwards an allowed OSC 52 write payload to the client's host clipboard bridge. No reply is expected (OSC 52 has no write-ack semantic).

`ClipboardBridgeReadRequest { session_id, request_id, selection }` asks the client to read the host clipboard for an allowed OSC 52 read. The client answers with `ClientMessage::ClipboardBridgeReadReply`; the server then runs the parked alacritty formatter against the returned payload and writes the OSC 52 reply back to the PTY.

All three variants honour the attach-time `clipboard_gating` negotiation: the server never emits them when the client failed to advertise support, and the client silently no-ops on receipt when its own cached `Welcome.clipboard_gating` is `false`.

### CI Run State

`CiRunState { repo_root, delta }` carries a bounded full replacement or head-identified clear for one of a repository's active pushed heads. Every delta names its head, so one root can carry up to [[crates/scribe-common/src/protocol/ci.rs#MAX_CI_TRACKED_HEADS]] independent snapshots.

The replacement contains trusted `owner/name`, head SHA, branch, at most 100 per-workflow run id/name/status/conclusion/timestamp entries, queued-to-terminal rollup, and stale overlay. `observed_at_epoch_secs` records the server clock for expiry separately from provider duration. Older snapshots without it use the latest workflow update. Elapsed text and dismissal are derived state, not wire fields.

`CiRunDetails { repo_root, details }` carries a head-qualified, bounded job
snapshot only to a participant with matching open demand. Each workflow keeps
at most 100 jobs, each job keeps at most 100 steps, and clients discard details
for a head or workflow run ID outside the visible replacement. The additive `unavailable` flag defaults to false. A true value ends loading after a permanent error.

#### State message round trip

Named MessagePack preserves the full state and its repository routing key.

#### Job-detail message round trip

Named MessagePack preserves job, workflow, timing, conclusion, and step fields
together with the repository routing key and head qualifier.

#### Capability and repository scoping

The server sends CI frames only to `ci_run_bar` participants attached to windows containing a workspace with the same project root.

Initial replay follows `Welcome` before the first `SessionList`. A replayed `Set` carries `replay: true` so inserting the next head does not retire finished siblings. The bit defaults to false and is consumed before storing the head. Losing a root clears its bands; acquiring a root replays its unexpired heads. The server checks detail visibility again before fetching jobs and delivering them.

#### Synchronized dismissal

The server stores the dismissed `(repo_root, head_sha)`, broadcasts `Cleared { head_sha }` to every capable matching participant, and suppresses that head.

One root can display several concurrent heads, so a root retains a dismissed head per stacked band, bounded by [[crates/scribe-common/src/protocol/ci.rs#MAX_CI_TRACKED_HEADS]]. Another head's updates leave those dismissals untouched; a dismissal ends with its own head's `Cleared`. Clear identity lets clients ignore a delayed clear for an older head instead of erasing its replacement.

`SessionList` returns all sessions grouped by workspace in response to `ListSessions`. Each [[crates/scribe-common/src/protocol.rs#SessionInfo]] carries independent window and icon titles, active AI state, AI provider hint, provider task label, shell basename, session context, CWD, and detected git branch — enough to restore tab ownership and status chrome without post-attach metadata fan-out. A batched `workspaces: Vec<WorkspaceListEntry>` field delivers per-workspace names, accent colors, split direction, and project root paths alongside the session list. `WorkspaceInfo` messages still exist for non-attach flows (session creation, auto-naming).

### Launch identity is local-only

`SessionInfo.launch_id` is a local-only restore selector and is absent from remote/shared session lists.

The server returns it only when a local requesting window owns the environment envelope. It clears `CreateSession.env_envelope_id` on remote connections before checking membership, so a shared desktop can start a new shell but cannot select saved environment or recovery data. Older payloads default the additive field to none.

When `SessionList` also includes a workspace tree, that tree is the authoritative workspace layout. The `split_direction` field is only needed for the legacy reconnect fallback where older servers omit the tree and the client must repair the linear default layout once during startup.

### Automation

Automation responses expose connected windows to the CLI and let the server forward actions into a specific client window.

`WindowList` returns the payload requested by `ListWindows`. `RunAction` delivers an [[crates/scribe-common/src/protocol.rs#AutomationAction]] to the target client, which executes it on the UI thread through the normal action handlers instead of a separate automation-only path. `ActionDispatched` acknowledges to the requester that the server successfully routed the action to a specific connected window.

### Update Notifications

`UpdateAvailable` announces a new version with a release URL. `UpdateProgress` reports download, verification, and installation state transitions. `UpdateCheckResult` answers a `CheckForUpdates` request.

The result variants are `NoUpdate`, `UpdateAvailable { version, release_url }`, and `Failed { reason }` (see [[crates/scribe-common/src/protocol.rs#UpdateCheckResultState]]). When the outcome is `UpdateAvailable`, the server also broadcasts the matching `UpdateAvailable` to every connected client so the regular client-side CTA stays in sync with the requester's inline status.

### Release List

`ReleaseList { state: ReleaseListResultState }` answers [[protocol#Client Messages#List Releases]]. Like `UpdateCheckResult`, it can ride a one-shot transient connection from the standalone settings window without registering as a connected client.

The `state` enum carried by [[crates/scribe-common/src/protocol.rs#ReleaseListResultState]] has three variants: `Fresh { releases }` for a cache hit within TTL or a just-completed cold fetch; `Stale { releases, reason }` for a cache hit past TTL while a background refresh is in flight (the cached vector still ships so the UI never goes blank); and `Failed { reason }` when no cache exists and the on-demand fetch failed.

Each [[crates/scribe-common/src/protocol.rs#Release]] carries `version`, `name`, `published_at`, `body_html` (pre-sanitized HTML rendered server-side from the GitHub `body` markdown), `prerelease`, and `html_url`.

### Error

`Error` carries a human-readable error message string. A refused `CreateSession` also carries `create_launch_id`; see [[protocol#Server Messages#Session Events#Create answers name their request]].

## Mobile Display Frames

The mobile session profile captures complete viewports and effective input modes from the server Term instead of resuming an ANSI parser. Explicit session control uses expiring epochs and sequenced input.

[[crates/scribe-server/src/session_frame.rs#capture]] reads a bounded viewport
without mutating the session's display offset or dimensions. Combining marks,
wide-cell spacers, underline color/styles and effective Kitty/DEC modes travel
explicitly through [[crates/scribe-remote-core/src/frame.rs#Frame]]. Adjacent
identical cells use bounded row runs; validation precedes client allocation.

`InputModes.wheel` defaults to false for older hosts. Only an alternate screen with SGR mouse tracking advertises this input. `InputAction::Wheel` carries a zero-based column, row and direction. [[crates/scribe-server/src/ipc_server/mobile_control.rs#encode]] checks the live modes and bounds before encoding one SGR button 64 or 65 press. Stale gestures produce no bytes. Sequence and input authority checks are the same as for keys.

Parser continuation state and both terminal grids stay on the host. A subsequent
frame reflects the host's result after a partial escape completes or an inactive
screen becomes visible, so reconnect requires no private Alacritty checkpoint.
The standalone capture is tested against the production attach/replay path;
graphics-capable reads add the committed image scene under the same lock.
The initial pull protocol permits one bounded response at a time and caps capture
cadence, so a slow observer cannot backpressure a PTY.

`Welcome.layout` (absent, so false, from older hosts) announces two further
requests. `Layout` returns
[[crates/scribe-remote-core/src/layout.rs#Window]] values: a tree of
workspaces split side by side or stacked, each with ordered tabs and the
host's active tab, each tab a tree of panes carrying a session id and its
grid and cell size. [[crates/scribe-remote-core/src/layout.rs#Window#valid]]
bounds depth and pane count before
[[crates/scribe-remote-core/src/layout.rs#Window#place]] turns the trees into
fractional rectangles and an aspect estimated from the panes' grids. A split
ratio that is not a number lays out down the middle. `Previews` names up to
twelve sessions and returns a validated
[[crates/scribe-remote-core/src/frame.rs#Frame]] for each one still running,
never with images. A client must not send either to a host that did not
announce them: an unknown request ends the connection.

`Welcome.project` (absent, so false, from older hosts) announces two more.
Both name a workspace, since a project is a workspace's and not a session's,
and need no attachment; a connection can already list every session and
look at any screen. Both also name the revision their sender holds, a number
that stays the same for as long as the content does, and are sent the
content only when that is not the current one. A phone that polls is
therefore answered in a few bytes until something it shows has changed.

`Project` returns [[crates/scribe-remote-core/src/project.rs#Project]]: the
pushed commits whose CI runs the host is showing, newest first, each with
its branch, rollup and workflow runs, and the project's issue board as lane
totals with the revision of the issues they count. It is a read of the
host's memory and starts nothing there. A board is described only once the
host has read it, so a project with none, and one whose board has never been
readable, both carry nothing. The reply also says what the host's clock
read, outside the revision, because a run's times are the host's and a phone
counts elapsed time on its own.
[[crates/scribe-remote-core/src/project.rs#Project#revision]] is the one
definition of a project's revision.

`Board` returns [[crates/scribe-remote-core/src/project.rs#Lanes]], the
board's issues in five lanes of at most 200 each. Revision zero is no board.
Unlike `Project`, asking says someone is looking at the board, and the host
reads it again once its copy has aged. A board's revision names what is on
it and leaves out when it was read, so reading an unchanged board again is
not news.

[[crates/scribe-remote-core/src/client.rs#Observer#project]] and
[[crates/scribe-remote-core/src/client.rs#Observer#board]] refuse a reply
that leaves its content out without the request having named it, and one
past its bounds
([[crates/scribe-remote-core/src/project.rs#Project#valid]],
[[crates/scribe-remote-core/src/project.rs#Lanes#valid]]). A run's state
travels as [[crates/scribe-remote-core/src/project.rs#RunState]], whose
`unknown` catches any name a build predates, so a host newer than a phone
cannot end its connection by naming a state. The profile has no request that
changes a run or an issue.

[[crates/scribe-remote-core/src/bootstrap.rs#Preamble]] retains the existing
`LanHello` name and adds an optional session-version offer.
An offering client uses reserved desktop version zero; old servers ignore the
extra field and refuse that desktop version. New servers authenticate first,
select the separate session profile, and send a profile `Welcome` after the
existing transport reply. Legacy window clients keep exact version matching.

A graphics-capable client sets `images` on `Read`; the frame then carries the
committed scene metadata for the captured screen, including the scene revision,
definitions, placements and host cell pixel size. Canonical RGBA is pulled with
bounded `Pixels` requests of at most 256 KiB, each validated against the
revision, definition identity and exact byte range. The revision identifies
pixels, not layout: it moves when a committed read creates, replaces or frees
an image definition, and stays put for text output and placements that only
move, since a program may reuse an image id with new pixels. The phone retains at most
8 MiB of canonical pixels per attachment; larger scenes are marked over budget
and rendered as a truthful diagnostic rather than partially painted.

The unreleased session profile remains version `1`. Frames include `ControlStatus`,
whose `role` is exactly one of observer, pending or holder, and whose additive
`shared` flag says the host shares the session: input then names epoch zero,
no claim is offered and none is accepted. A status never carries both `shared`
and an epoch, and the client rejects one that does.
[[crates/scribe-remote-core/src/session.rs#Refusal]] and
[[crates/scribe-remote-core/src/session.rs#ControlRole]] each end in an
`unknown` that catches any name a build predates, as `RunState` does, so a
host newer than a phone cannot end its connection by naming a new reason or
role; a host never sends `unknown` itself, and an unknown role observes.
`Claim`, `Release` and `Input` require the current attachment UUID. Claims require
a delivered frame; under request-and-grant they return `pending` status and
`Release` with epoch zero withdraws the petition. `ApprovalDenied` appears once
after a denial or lapse. `SessionControls` inventories carry pending requests
so a desktop prompt follows them, and `SessionControlDecision` answers one. Input carries the granted
epoch and an increasing sequence; repeated sequences never reach the PTY. Committed
text excludes control characters, may explicitly append Enter in the same write,
and shares the 4 KiB encoded-input limit with keys. A `Paste` action carries
text whose only control characters are tabs and line breaks, so it can never
forge the end marker; the host writes it unchanged, wrapped in the DEC 2004
markers when the application enabled bracketed paste, within the same limit.
`Resize` names the held
epoch and a grid within the frame cell ceiling; `Resized` confirms the applied
size and later frames carry it. Observers cannot resize. A key action is a complete
virtual stroke; only `Pressed` input is accepted and the server appends a release
when negotiated keyboard flags require one. `Written` acknowledges PTY
write completion, not command execution. `Uncertain` ends control and requires
inspection rather than retry. Reconnecting restores observation only.

## Local Compatibility Shims

A local client and server can be two different builds, because a window is a process that outlives a server upgrade. Each extra wire spelling kept for that pair is listed here with what ends its need.

The local socket has no version gate like [[crates/scribe-common/src/protocol.rs#REMOTE_PROTOCOL_VERSION]]. Negotiation is the serde-default capability fields of `Hello` and `Welcome` ([[protocol#Client Messages#Connection]]); those are not shims and are not listed. Server-to-server handoff state and the client's restore snapshots are separate compatibility surfaces with their own versions.

### What a mixed pair needs

Whether a change needs a shim follows from what the older reader does with a frame it cannot decode.

- A client frame the server cannot decode is skipped ([[server#Server#Startup#Frame Error Policy]]). A new or changed `ClientMessage` needs no shim.
- A field added to an existing message is ignored by an older reader, and `#[serde(default)]` lets a newer reader accept a frame without it. It needs no shim.
- A server message type the client has no name for is skipped by clients built since 2026-12-23 ([[client#GPUI Client Spike#Session Lifecycle#Frames from a newer server]]). An older client ends the connection on it and redials without end, so a new type is sent only to a client whose `Hello` advertised it.
- A known server message whose body the client cannot decode ends the connection in every build: a new enum value such as `AiProvider::Pi`, or a field the old build requires. This case needs a capability bit plus a downgrade, or the old field kept.

### Sunset rule

A shim is deleted when the oldest build still supported as a local peer no longer needs it. That floor is a decision recorded here and raised by hand; today none is set, so nothing below is deleted.

The floor is named by generation ([[protocol#Protocol#Local Compatibility Shims#Build identity]]). Every shim in the inventory is for a peer that announces none, so a floor of generation 1 ends all six.

Nothing enforces the floor at run time. A peer below it is not refused or disconnected; it stops being shimmed and degrades as the previous section describes. A shim that also crosses a remote link is deleted together with a [[crates/scribe-common/src/protocol.rs#REMOTE_PROTOCOL_VERSION]] bump, because that link is exact-match.

A new shim gets a row in the inventory in the commit that adds it, and that commit raises the generation: the row names the new number as the generation that no longer needs the shim.

### Build identity

Each side announces [[crates/scribe-common/src/protocol.rs#LOCAL_PROTOCOL_GENERATION]] as `protocol_generation`: the desktop client in `Hello`, the server in `Welcome`. It is how a local build is named to its peer.

The field is `Option<u32>`, serde-default and left off the wire when `None`, so a frame from a build that announces none is byte-identical to one written before the field existed, and an older reader ignores it. A missing value means the peer predates the field, or is a harness standing in for such a peer: [[crates/scribe-common/src/protocol.rs#ClientMessage#bare_hello]] and [[crates/scribe-common/src/protocol.rs#ServerMessage#bare_welcome]] announce none.

Nothing is refused, withheld or downgraded on the number. Each side logs the other's once per connection: the server on `Hello` in [[crates/scribe-server/src/ipc_server.rs#claim_hello_window]], the client on `Welcome` in [[crates/scribe-client/src/main.rs#on_welcome]]. The frame also crosses remote links, where it is equally inert; the exact-match remote version still governs there.

Generation 1 is the first build to announce one. Such a build needs none of the shims below: it reads provider-tagged task labels, does not require `login_name`, decodes `AiProvider::Pi` and `AiState::WaitingForBackground`, never sends `ScrollBottom`, and skips a server message type it has no name for.

`protocol_generation_is_additive_in_both_directions` in `protocol/tests/capabilities.rs` pins that announcing a generation adds exactly one trailing key to the handshake bytes pinned before the field existed. The golden fixture's `local_hello_generation` and `local_welcome_generation` records pin the same on the fixture side, beside the unchanged `local_hello_new` and `local_welcome_new`.

### AI value downgrades

A new `AiProvider` or `AiState` value is the case that needs a downgrade, and where each server frame keeps such values is decided in one place: `ai_metadata_mut` in [[crates/scribe-common/src/protocol.rs]].

It matches every `ServerMessage` variant without a wildcard arm. The variants that carry nothing are one pattern macro, `server_frames_without_ai_metadata`, so a new variant does not compile until it is added to that list or given an arm, and a variant that starts to carry an AI value has to be taken off the list. [[crates/scribe-common/src/protocol.rs#ServerMessage#make_pi_provider_compatible]] and [[crates/scribe-common/src/protocol.rs#ServerMessage#make_background_wait_compatible]] both act on what it returns, and [[crates/scribe-common/src/protocol.rs#ServerMessage#carries_ai_metadata]] is the same split as a cheap test.

The server applies them in [[crates/scribe-server/src/ipc_server/output.rs#OutputSink#compatible_message]] and restates no variant: a frame is copied only when it carries AI values and the peer lacks a capability. `AgentResponse` is on the carries-nothing list on purpose. Its snapshot states are downgraded where the reply is built, by the request's own `ai_background_wait`, in [[crates/scribe-common/src/agent.rs#AgentResponse#make_background_wait_compatible]], which matches every payload without a wildcard for the same reason.

Two boundaries are outside this: server-to-server handoff state declares a version for the values it carries ([[test#Test Harness#Pi Provider Compatibility#Remote and handoff version gates]]), and the client's restore snapshot, which writes a Pi launch as it is and promotes a `ShellTool::Pi` record an older build wrote in [[crates/scribe-client/src/restore_replay.rs#promote_pi_replay_launches]].

### Inventory

Every local shim in [[crates/scribe-common/src/protocol.rs]] and what it is waiting for.

| Shim | Kept for | What ends it |
| --- | --- | --- |
| `CodexTaskLabelChanged` and `CodexTaskLabelCleared`, still the spelling the server sends for Codex labels | Clients built before 2026-05-02, which have no provider-tagged `TaskLabelChanged` | First the server sends `TaskLabelChanged { provider: CodexCode }`, once those clients are below the floor. Then the variants are deleted, once servers older than that change are below it too. |
| `SessionInfo.codex_task_label`, written beside `task_label` and read as its fallback | The same clients, and servers built before 2026-05-02 | The server stops writing it and the client stops reading it in the same two steps. Handoff state keeps its own copy under its own version. |
| `ScrollBottom`, which no server has sent since 2026-08-16 | Servers built before 2026-08-16 | Deleted once those servers are below the floor. A client that drops the variant skips the frame instead of snapping to the bottom. |
| `LegacyLogin`, an empty `login_name` still written in `ControllerInfo`, `ParticipantInfo` and `WindowTakenOver` | Clients built before remote protocol 14, which require the key | Deleted once those clients are below the floor. |
| `Hello.pi_provider` and `Welcome.pi_provider`, with `pi_launch_metadata` and `make_pi_provider_compatible` | Peers that cannot decode `AiProvider::Pi` | The downgrades and the legacy `ShellTool::Pi` launch path are deleted once peers that do not advertise the bit are below the floor. |
| `Hello.ai_background_wait` with `make_background_wait_compatible` | Clients that cannot decode `AiState::WaitingForBackground` | The downgrade is deleted once clients that do not advertise the bit are below the floor. |

`ScrollBottom`, the two Codex variants and `LegacyLogin` are also remote-visible, so each of those deletions carries the version bump the sunset rule names.

## Remote Protocol

Feature 013 carries the existing framed protocol over TCP to another of the user's tailnet machines, layering a remote-only preamble, single-controller takeover, and typed refusals over the local message catalogue.

The full wire contract is `specs/013-remote-window-control/contracts/remote-protocol.md`. The local Unix-socket path is unchanged: the preamble and every remote-only message never appear locally, and the new `Hello.takeover` flag defaults `false` via serde so existing clients keep today's behavior. See [[server#Remote Control]] for the owning-side implementation and [[client#Remote Control]] for the connecting side.

Feature 015 bumps [[crates/scribe-common/src/protocol.rs#REMOTE_PROTOCOL_VERSION]] to `3` (`specs/015-multi-machine-sharing/contracts/remote-protocol-v3.md`) and layers an additive multi-machine-sharing delta over the v2 catalogue: control-handoff frames, a full-state roster broadcast, sharing fields on `WindowInfo`, an additive `Welcome.participant_id`, and a `Resize` reinterpreted as a per-participant viewport report. Every addition is `#[serde(default)]` and rides the existing framing. Because negotiation stays exact-match, a v2 peer never enters a share — it is refused `IncompatibleVersion` with both versions named, never a half-join (FR-014). See [[protocol#Remote Protocol#Sharing Messages]].

Feature 018 bumps the same constant to `4` because `CreateSession.ai_launch` is remote-visible. The exact-match gate makes v3/v4 remote pairs refuse with `IncompatibleVersion`. Local AI frames are structured-only; package installation makes the upgraded server ready before relaunching the updated client. The additive field's serde default remains for old/custom command frames.

Terminal-images v1 bumps the constant to `5` because capabilities, live output boundaries, and generation-tagged replay are remote-visible. A typed mismatch names both versions and whether client or server must update; local capability fields remain default-false for old/new Unix-socket decoding. See [[terminal-images#Terminal Images#Typed IPC Contract]].

CI run state bumps the constant to `6` because state and dismissal cross tailnet and LAN connections. Job-detail demand and snapshots extend unreleased v6 under the same `ci_run_bar` capability rather than advancing it again. Local mixed-generation safety still comes from the default-false gate.

Suppressed AI ED 3 changes bump the constant to `7`: the server no longer emits a synthetic `ScrollBottom`, and newer clients preserve a scrolled viewport on receipt of that legacy frame. Both effects change terminal-frame semantics on remote connections.

Structured Pi provider support bumps the constant to `8` because remote session metadata, live AI state, and task-label frames may now carry `AiProvider::Pi`. The local Unix-socket path stays on additive capability negotiation rather than a version gate: `Hello.pi_provider` / `Welcome.pi_provider` default `false` via serde, and a peer that did not advertise support receives session and live frames downgraded to legacy `ShellTool::Pi` metadata in place of structured Pi state.

`AiState::WaitingForBackground` bumps the constant to `11` for the same reason: session metadata and live AI state may carry a value a v10 peer cannot decode. Locally, `Hello.ai_background_wait` negotiates it the same additive way, downgrading the state to `Processing` for a client that did not advertise it.

Per-session desktop control notices advance the desktop remote protocol to `12`,
and reducing sharing to two modes advances it to `13` ([[protocol#Remote Protocol#Sharing Messages]]).
`Welcome.session_controls`, defaulting false, gates `SessionControlsReady`.
Only advertised servers receive that opt-in. `SessionControls` carries holders
and current generations for every session in the window, and an additive
`devices` list of every phone or tablet connected to the machine, each with
the session it has open and a `SessionDeviceRole`. Negotiated `KeyInput`
and `PasteInput` require a matching generation at the PTY write boundary. A paste is
bounded at 4 MiB and its complete bracketed transaction holds the session's
input-handoff barrier. Individual PTY writes remain chunked so terminal replies
can flow. Old local servers that do not advertise support keep old chunking. `ReclaimSession` targets one owned session and
requires an eligible registered participant. Old clients never receive these
notices. The separate mobile session profile stays at version `1`.

### Remote Transport

Tailscale and trusted LAN desktops use mutual TLS and the same [[protocol#Transport#Frame Format]] as local desktop IPC. The host binds only eligible addresses for each enabled route.

[[server#Remote Control#Accept Path]] enforces an exact desktop [[crates/scribe-common/src/protocol.rs#REMOTE_PROTOCOL_VERSION]] match and a limit of eight established connections per transport, separate from the 32 local slots. The remote preamble has its own smaller size limit. Desktop application frames use the 64 MiB limit after admission.

The desktop advertises `Hello.binary_output`. Only an opted-in connection receives `PtyOutput.data` and `SessionReplay.replay_zstd` as MessagePack binary rather than integer arrays. [[crates/scribe-common/src/framing.rs#write_server_message]] keeps the same message tags, field names and frame bounds. Both representations decode on new desktops. A missing offer means arrays, and old hosts ignore the offer. Version 14 peers therefore interoperate without upgrading together. Input, persisted replays, JSON and the mobile session profile retain their existing encodings.

### Protocol Compatibility After Feature Removal

A retired feature was deleted without a compatibility shim while later remote-visible additions advanced the exact-match protocol version.

Deleting four message variants and six supporting types left
[[crates/scribe-common/src/protocol.rs#REMOTE_PROTOCOL_VERSION]] at `3`.
Feature 018 later advanced it to `4` for structured AI launch, and
terminal-images v1 advances it to `5`.
CI run state later advances it to `6`.
Suppressed AI ED 3 terminal-frame semantics later advance it to `7`.
Structured Pi provider remote state later advances it to `8`.

Local Unix-socket IPC has no version negotiation, so a version bump provides no protection for the mixed-generation path affected by the deletion. It would instead arm the silent LAN-peer rejection forbidden by FR-014 in spec 015.

Repository precedent also left the version unchanged across three earlier remote-visible semantic changes. Together, those constraints make outright deletion at version `3` safer and more consistent than either a staged wire shim or a bump.

### Preamble Handshake

The first frame a remote client sends, once mutual TLS is up, MUST be `ClientMessage::LanHello` (device name, protocol version); it carries no window or session data so the owner can decide before anything is revealed (FR-003).

It is the same frame on both transports. The owner answers `ServerMessage::LanApprovalPending` while a device it has not seen waits for its user, then one `ServerMessage::LanApprovalResult { approved, refusal, version_mismatch }` — see [[server#Remote Control#Accept Path]]. Every refusal reaches the dialer as a typed [[crates/scribe-common/src/protocol/remote.rs#LanRefusal]] so distinct UX-002 copy is possible: `Declined` (the owner said no, or did not answer in time), `Disabled` (raced a live disable), `IncompatibleVersion` (with both versions and which side to update in `version_mismatch`), `Busy` (connection cap reached), and `NotTrustedNetwork`. The same enum is the canonical audit taxonomy ([[server#Remote Control#Audit Log]]). A failed TLS handshake or a malformed first frame closes bare with nothing to reply to, which is why transient no-`Hello` connections (update checks, hook events) stay local-only.

Tailscale had a preamble of its own until protocol 14: `RemoteHandshake` over plain TCP, answered by `RemoteHandshakeReply` with a `RemoteRefusal` that included `Unauthorized` (not this machine's Tailscale account) and `IdentityUnavailable` (WhoIs down). All three are gone with the account rule ([[server#Remote Control]]), and `RemoteDisconnect` now carries a `LanRefusal`. A device is named by what it advertises, so `WindowTakenOver`, `ControllerInfo` and `ParticipantInfo` no longer carry a login name beside the device name.

They still write one, empty ([[crates/scribe-common/src/protocol.rs#LegacyLogin]]). A window is a process that outlives a server upgrade, the local socket has no version check, and a client's reader ends the connection on a message it knows whose body it cannot decode ([[client#GPUI Client Spike#Session Lifecycle#Frames from a newer server]]). A window built before the name went therefore could not read a roster without it: it reconnected, was sent the same roster, and reconnected again, which is what the dev install showed for the second and a half before its windows were replaced. Nothing reads the field, and it can go once no client older than protocol 14 can be running against a newer server.

### Takeover

`ClientMessage::Hello.takeover` defaults to `false`. The picker names a window without requesting takeover. [[crates/scribe-server/src/ipc_server.rs#claim_mode_for]] combines the claim with the host's sharing mode and the caller's transport.

- A plain local claim of an occupied window gets a different window. An explicit local share join can join a shared window.
- A remote claim of an occupied shared window joins subject to the participant limit, even if it requests takeover. It cannot evict the other participants.
- A plain remote claim of an occupied exclusive window receives `Welcome` followed by `WindowTakenOver`. An explicit reclaim can replace the controller in exclusive mode.
- An unnamed `Hello` can adopt a detached window. The picker's **New window** row supplies a fresh id instead. Selecting an existing id after a lost connection reopens that window's sessions.

All per-connection state — the `clipboard_gating` capability bit and clipboard-bridge routing — follows the NEW controller's `Hello` from the moment of the swap; no stale capability survives a takeover ([[server#Remote Control#Takeover and Control]]). On `WindowTakenOver` the displaced client stops sending input, dims and freezes its last frame under a banner naming the controller, and offers one-action reclaim; it expects no further `PtyOutput` (no fan-out in v1) — see [[client#Remote Control#Displaced and Lost Control]].

### Local Share Join Intent

`ClientMessage::Hello.join_window` distinguishes an explicit local share join from an ordinary named restore claim.

The `SCRIBE_JOIN_WINDOW` launch path sets the bit, and so does the [[client#GPUI Overlays#Window Manager|window manager]] when it opens a window this machine is not showing. The server requires it before a local claim may join a connected window, except one that only remote desktops are left in, which a local claim naming it comes back to ([[server#Remote Control#Sharing#When the owning machine's view goes]]), while remote join, reconnect, and takeover rules remain unchanged. The field defaults to `false` when absent, so an old client's named claim is safe. Its additive map field is ignored by old servers, matching the existing `terminal_images` compatibility pattern.

### Disconnect and Sever

`ServerMessage::RemoteDisconnect { reason }` is a best-effort final frame the owner sends before closing a remote connection for a policy reason; v1's only reason is `Disabled` (remote access turned off).

The host closes the stream even if it cannot deliver the notice. Without that frame a client cannot distinguish an unreachable host from a disabled listener. The host retains its sessions. See [[server#Remote Control#Disable and Sever]] and [[client#Remote Control#Reconnect State Machine]].

An established desktop uses the existing `ListWindows` and `WindowList` pair as a round trip on the authenticated session stream. It allows one outstanding probe, independent of terminal output. A timeout closes the whole stream rather than continuing after a partial frame. This requires no new message or version change. See [[client#Remote Control#Reconnect State Machine]].

### Peer Discovery

`ClientMessage::ListRemotePeers` / `ServerMessage::RemotePeerList { peers }` feed the connect picker from the connecting machine's OWN local server, the only party that talks to tailscaled.

Each [[crates/scribe-common/src/protocol/remote.rs#RemotePeerInfo]] carries a MagicDNS name, a dial address, and an online flag, for every machine on the tailnet: being listed admits nothing, since the machine dialed still approves the device. These are local-socket-only, answered on the connecting client's own local connection on BOTH the pre-`Hello` transient path AND the post-`Hello` frame the live picker session sends ([[crates/scribe-server/src/ipc_server.rs#dispatch_message]] handles it only when the connection is local, `is_remote` false); a remote peer is refused on both paths (a non-`Hello` first frame closes; a post-`Hello` remote sender falls through unhandled), so it cannot enumerate a third machine's tailnet view. The GUI client never speaks LocalAPI directly — the peer list is resolved server-side in [[server#Remote Control#Tailnet Identity]].

### Local Env Query

`ClientMessage::GetRemoteEnv` / `ServerMessage::RemoteEnv { tailscale_detected }` report whether Tailscale is detected on the connecting machine at all, for the Settings → Remote section.

Like [[protocol#Remote Protocol#Peer Discovery|ListRemotePeers]] it is a transient local-socket-only helper resolved from this machine's own LocalAPI view: on a remote transport it is refused as a non-`LanHello` first frame. Any LocalAPI failure fails closed to `tailscale_detected: false` (FR-015), which drives the passive "Tailscale not detected" notice. The reply once carried the signed-in account's name, which the settings page showed as who may connect; that is now the approved devices. The owning-side resolution lives in [[server#Remote Control#Tailnet Identity]] and the settings-host consumer is [[settings#Config Application#Remote Keys]].

### Window Probe

An already-authorized remote connection may send `ClientMessage::ListWindows` as a read-only frame BEFORE its `Hello`, receiving a `ServerMessage::WindowList` of the peer's windows to populate the connect picker (FR-005).

The probe registers no window and claims no control: [[crates/scribe-server/src/ipc_server.rs#establish_client_window]] is a loop that answers the `WindowList` and keeps reading, so the probe then closes or a `Hello` may follow on the same link. Every OTHER non-`Hello` first frame after an accepted handshake still closes — the transient no-`Hello` helpers (update checks, hook events, `ListRemotePeers`, `GetRemoteEnv`) stay local-socket only over TCP. This is distinct from [[protocol#Remote Protocol#Peer Discovery]], which lists the connecting machine's OWN peers; the probe lists the dialed peer's windows.

### Window Context Fields

[[crates/scribe-common/src/protocol.rs#WindowInfo]] (carried by [[protocol#Server Messages#Automation]] `WindowList` and the `Welcome` unconnected-window list) gains two additive, `#[serde(default)]` fields for feature 013: `workspace_names` and `controller`.

`workspace_names` lists the window's distinct named workspaces in session order, feeding the remote connect picker's window list (FR-005); it is built by [[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#workspace_names_for_window]]. `controller` is an [[crates/scribe-common/src/protocol.rs#ControllerInfo]] (device + login name) present only while a remote peer holds the window and `None` when it is unconnected or locally controlled — this lets window-listing and status surfaces mark remotely-controlled windows, including remotely-created ones that never had a local client (FR-009b, SC-006). Both are empty or `None` from an older server.

Feature 015 adds three more `#[serde(default)]` fields for shared windows: `participants` (a `Vec<ControllerInfo>` of the attached remote participants, empty from an older server or a locally-controlled/unconnected window), `mode` (an `Option<SharingMode>`; `None` decodes from older servers), and `participant_count` (the attached-machine count). The retained `controller` still names the sole holder in `SingleController` mode and the current `holder` — or `None` when unheld — in shared modes; the connect picker reads `participants`/`participant_count` to show share occupancy ("N attached") instead of 013's binary in-use flag ([[client#Remote Control#Connect Picker]]).

### Sharing Messages

The sharing layer of the remote protocol: a full-state roster broadcast, a share-ended notice, an additive `Welcome.participant_id`, and a reinterpreted `Resize`.

The owning-side handling is [[server#Remote Control#Sharing]] and the connecting side is [[client#Remote Control]]. Version `13` removed the take-turns mode and with it the `ControlClaim`, `ControlRequest` and `ControlGrant` client frames, the `ControlRequested` and `ControlDenied` server frames, the roster's `holder` and each entry's `is_holder`: sharing has two modes, and in neither does control pass between machines attached to one window.

`ShareRoster { window_id, participants, mode }` is a full-state broadcast, never a delta, on every join, leave, ejection, mode change and committed workspace move ([[server#Workspace Move#Share route migration]]); each `participants` entry is a [[crates/scribe-common/src/protocol.rs#ParticipantInfo]] (`participant_id`, `device_name`, `login_name`, `is_local`) reusing the `device_name`/`login_name` pair of [[crates/scribe-common/src/protocol.rs#ControllerInfo]]. `ShareEnded { window_id, reason }` (a [[crates/scribe-common/src/protocol.rs#ShareEndReason]]: `OwnerClosed` / `WindowClosed` / `ModeChangedToSingleController`) is sent to remote participants when the share ends with its owner, when the owner kills the window, or when it switches to take control ([[server#Remote Control#Sharing#When the owning machine's view goes]]). Either way they also receive the legacy `WindowTakenOver`, because the share is over and they no longer belong to the window: it is the frame a desktop acts on, and after it the server refuses what they ask about the window ([[server#Startup#Frame Policy Tables]]). `ShareEnded` is always sent first, so the roster is torn down before the desktop stops reading: a displaced desktop skips every frame after `WindowTakenOver`. The remaining desktop gets a final `ShareRoster` with `SingleController` so it resumes exclusive resizing. A mode change invalidates cached viewport reports.

`WindowTakenOver { device_name }` is the take-control frame: sent for an exclusive takeover and for the switch from share to take control, it freezes the displaced window under its banner ([[client#Remote Control#Displaced and Lost Control]]). It is never sent for a shared join, which keeps every machine live and uses `ShareRoster`.

`Resize { session_id, size }` keeps its exact v2 wire shape but changes meaning in a share (v3): each participant's `size` is stored under `session_id` rather than setting the grid directly, and the server drives that session's grid to `min(rows)` × `min(cols)` across participants reporting that same session, batched for 50 ms after idle and paced at 250 ms during a drag ([[server#Remote Control#Sharing]]). In a shared window it is accepted from any attached participant, so a smaller window can drive smallest-wins; only `SingleController` keeps the legacy controller-gated direct grid-set. It is wire-identical to v2, but a v2 peer never shares, so the reinterpretation only applies among v3 peers.

`Welcome` gains an additive `participant_id: Option<u64>` (`#[serde(default)]`) carrying the connection's own server-assigned id in the window's share, so a client matches itself in a later `ShareRoster` exactly (its own `is_holder`) rather than by device name; `None` from an older server or a claim that registered no participant (a lost-control landing). `Hello` is unchanged — a joiner needs no new field because sharing is the owner's mode, not the joiner's request, and `takeover: true` keeps its exact 013 meaning (an exclusive claim that ends any share). The participant-limit refusal reuses the existing `Busy` refusal — no new variant (FR-018) — and the local Unix-socket path is completely unchanged (SC-006).

### LAN Transport

Feature 014 adds a second remote transport beside 013's tailnet path: a Tailscale-free LAN link over mutual TLS, found by mDNS and gated by explicit device approval. A separate opt-in, off by default.

Its handshake is now the only one, used on the tailnet too ([[protocol#Remote Protocol#Preamble Handshake]]).

The wire contract is `specs/014-lan-remote-control/contracts/lan-protocol.md`. Every addition is serde-default-tolerant and rides the SAME [[crates/scribe-common/src/protocol.rs#REMOTE_PROTOCOL_VERSION]] — bumped to `2` for 014, `3` for feature 015 ([[protocol#Remote Protocol#Sharing Messages]]), `4` for feature 018 structured AI launch, `5` for terminal-images v1, `6` for CI run state, `7` for suppressed AI ED 3 terminal-frame semantics, `8` for structured Pi provider remote state, `9` for the Beads flow capability, `10` for per-cell underline styles ([[protocol#Screen Snapshots#ScreenCell]]), without which a peer replays every underline as a single line, `11` for the `WaitingForBackground` AI state, `13` for the two sharing modes, and `14` when Tailscale took this handshake and lost its own — under 013's exact-match policy, so a version mismatch is refused with both versions named. The LAN listener binds `remote.lan.port` (default 46062, distinct from the tailnet 46061) only while enabled and on a trusted network. The owning side is [[server#Remote Control#LAN Accept and Approval]] and the connecting side is [[client#Remote Control#LAN Dial]].

### LAN Discovery

LAN peers are found over mDNS/DNS-SD (service `_scribe._tcp.local.`), the control port riding the SRV record and TXT carrying `id`, `protovers`, and `host`. Discovery runs only while LAN access is enabled and the current network is trusted.

`ClientMessage::ListLanPeers` / `ServerMessage::LanPeerList { peers }` feed the connect picker from the connecting machine's OWN local server — the only party that runs mDNS — each a [[crates/scribe-common/src/protocol/remote.rs#LanPeerInfo]] (device id, display name, resolved addresses, port, protocol version). Like 013's `ListRemotePeers` they are local-socket-only, answered on the connecting client's own local connection on BOTH the pre-`Hello` transient path AND the post-`Hello` frame the live picker session sends ([[crates/scribe-server/src/ipc_server.rs#dispatch_message]], gated to local `is_remote` false); a remote peer is refused on both (a non-`LanHello` / non-`RemoteHandshake` first frame closes; a post-`Hello` remote sender is ignored), so it cannot enumerate a third machine's LAN view. Browse filters ignore self (own `id`), dedupe by TXT `id`, drop addresses outside the current LAN subnet, and exclude tailnet/VPN interfaces. The picker retains an advertisement whose TXT `protovers` differs from [[crates/scribe-common/src/protocol.rs#REMOTE_PROTOCOL_VERSION]] as a disabled row naming both versions and the machine to update, so discovery never hides a mismatch before the exact-match gate can explain it (FR-014). Merging a compatible LAN peer with a tailnet peer is a **UX convenience, not a trust boundary**: the two are matched heuristically by machine name/hostname (TXT `host` vs. the tailnet MagicDNS name) because the LAN `device_id = SHA-256(SPKI)` and the tailnet identity are different namespaces (013's `RemotePeerInfo` carries no Scribe device id). A confidently name-matched dual-reachable peer is shown once with the direct LAN path preferred (FR-008); an incompatible LAN row never consumes a usable same-name Tailscale route. See [[client#Remote Control#Connect Picker]].

### LAN Preamble and Approval

After the mutual-TLS handshake the LAN dialer's FIRST frame is `LanHello` — carrying a display name and protocol version but no window or session data — so the owning side can gate on device approval before anything is revealed (SEC-001).

The cryptographic identity is the pinned TLS client cert (`device_id = SHA-256(SPKI)`, FR-005), NOT `LanHello.device_name`, which is a display label only. A pinned (already-trusted) device proceeds straight to the version gate; an unknown device is held pending the owning user's explicit decision. The owner first sends `ServerMessage::LanApprovalPending` — MUST precede any window data so the dialer can show "waiting for approval on `<peer>`" (FR-014, US2.5) — then raises the prompt on ITS OWN local client via `ServerMessage::LanApprovalRequest { request_id, device_name, fingerprint_words, network_label, name_collision }`; that client replies `ClientMessage::LanApprovalDecision { request_id, approve }` over its local socket (the GUI never handles the remote TLS stream, and both are refused over any remote transport). The terminal outcome is `ServerMessage::LanApprovalResult { approved, refusal }`, whose `refusal` is a typed [[crates/scribe-common/src/protocol/remote.rs#LanRefusal]] present iff `!approved`: `Declined`, `NotTrustedNetwork`, `Disabled`, `IncompatibleVersion`, or `Busy` — the canonical UX-002 copy and audit taxonomy. On approve the server writes a trusted-device pin and proceeds to the 013 attach flow; on decline/timeout it reveals nothing. There is NO `IdentityChanged` refusal: a reinstalled peer presents a new, unpinned `device_id` and is a normal unknown device, with `name_collision` flagging a reused display name as an informational hint only (never a trust key).

### LAN Trust and Discovery Helpers

Settings and the connect flow manage LAN trust by talking to their OWN local server — the only party that owns mDNS, the device identity, and the trust stores. These helpers are local-socket-only, refused over any remote transport.

`ClientMessage::ListTrustedDevices` / `ServerMessage::TrustedDeviceList { devices }` list approved peers as [[crates/scribe-common/src/protocol/remote.rs#TrustedDeviceInfo]] (name, fingerprint words, hex device id, approval time); `ClientMessage::RevokeTrustedDevice { device_id }` removes a pin and severs only that device's live LAN connection (FR-010). `ClientMessage::ListTrustedNetworks` / `ServerMessage::TrustedNetworkList { networks, current_trusted }` list [[crates/scribe-common/src/protocol/remote.rs#TrustedNetworkInfo]] and whether the current network is among them (driving the active/dormant status line, UX-004); `ClientMessage::AddCurrentNetworkTrusted` marks the current network trusted (acked, or errored when it cannot be fingerprinted) and `ClientMessage::RemoveTrustedNetwork { id }` removes one (going dormant if it was the current network). `ClientMessage::GetLanEnv` / `ServerMessage::LanEnv` report THIS machine's own device fingerprint (word list + hex, for the optional out-of-band MITM compare, FR-006) and whether the current network is addable. `ClientMessage::GetLanDialIdentity` / `ServerMessage::LanDialIdentity { available, cert_der, private_key_pkcs8_der }` hand a co-located connecting `scribe-client` THIS machine's own device identity (public cert + sealed `PKCS#8` key) so the dialer builds its mutual-TLS identity without reading the OS keyring from a different binary — the server is the SOLE keychain accessor (macOS legacy `SecKeychain` per-binary ACLs deny a cross-binary key read); the reply carries private key material and, like the other helpers, never crosses a remote transport. The owning-side resolution lives in [[server#Remote Control#LAN Trust Management]] and the settings consumer is [[settings#Config Application#Local Network Keys]].

## Screen Snapshots

The per-cell terminal-state wire format, defined in [[crates/scribe-common/src/screen.rs#ScreenSnapshot]]. Used by tooling (`RequestSnapshot`, scribe-cli, scribe-test JSON/PNG capture) that needs a direct cell-level representation. The client reattach path uses the denser [[protocol#Server Messages#Terminal Output#SessionReplay]] format instead.

### ScreenSnapshot

A complete serializable screen state containing: a flat `Vec<ScreenCell>` grid (rows x cols), grid dimensions, cursor position and style, and cursor visibility.

Also includes alternate screen mode flag and scrollback history as a separate cell vector with a row count.

### ScreenCell

Each cell holds a character, foreground and background [[protocol#Screen Snapshots#ScreenColor]], and a flags struct with booleans for bold, italic, underline, strikethrough, dim, inverse, hidden, and wide.

Underlined cells also carry an `underline_style` of single, double, curly, dotted or dashed, because a terminal draws five underlines and a boolean alone cannot round trip them. The field is only meaningful while `underline` is set, and defaults to single so snapshots written before it existed still decode. [[crates/scribe-common/src/screen_replay.rs#snapshot_to_ansi]] replays them as SGR `4`, `4:2`, `4:3`, `4:4` and `4:5`; the parser reads SGR `21` as cancel-bold, so double underline must use the subparameter form.

### ScreenColor

Three representations: `Named(u16)` for semantic colors (values above 255 indicate Foreground, Background, etc.), `Indexed(u8)` for the xterm-256 palette, and `Rgb { r, g, b }` for direct 24-bit color.

## Identity Types

UUID-based newtypes defined in [[crates/scribe-common/src/ids.rs]] provide type-safe identifiers.

`SessionId`, `WorkspaceId`, and `WindowId` each wrap a UUID, generated by the `define_id!` macro, and display as an 8-character prefix for logging.

## AI Process State

Defined in [[crates/scribe-common/src/ai_state.rs#AiProcessState]]. Tracks the current AI state and optional metadata for resuming provider sessions.

Tracked fields include state (`idle_prompt`, `processing`, `waiting_for_input`, `permission_prompt`, `error`, `waiting_for_background`), tool name, agent identifier, model name, context usage percentage (0-100), and optional provider conversation IDs.

Optional metadata fields are sticky across same-provider state changes via [[crates/scribe-common/src/ai_state.rs#AiProcessState#merge_partial_from_previous]] — the [[server]] applies the merge before broadcasting `AiStateChanged` so partial events from state-only hooks do not erase live values like the context-window fill last set by an earlier same-provider state event. Stickiness stops at a conversation boundary: an event naming a different conversation than the stored state starts from nothing, so the retired conversation's fill cannot leak into the new one's meter.

Context-window % updates flow through a dedicated channel: status-line / usage-poll producers emit `HookEventKind::ContextChanged` (see [[server#Hook Channel]] and [[crates/scribe-common/src/hook.rs#HookEventKind]]) which [[crates/scribe-server/src/ipc_server.rs#send_ai_context_change]] applies as a partial patch on the existing live state. State transitions stay owned by the per-provider hook events so a periodic context refresh never resets a hook-set state.

A refresh repeating the percentage already on the live state is dropped before the patch and the broadcast. Status lines poll on a timer and re-report an unchanged fill for as long as the context does not move, so without the equality guard every poll would cost a registry write and an `AiStateChanged` frame to every attached client carrying nothing new.
