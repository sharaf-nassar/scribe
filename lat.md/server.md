# Server

The scribe-server is a long-running daemon that owns PTY sessions, manages workspaces, and coordinates zero-downtime upgrades.

## Startup

[[crates/scribe-server/src/main.rs#parse_args]] handles `--help`, `--version`, and invalid arguments before server setup.

Those paths return before environment, logging, runtime, lock, socket, or PTY setup. Valid `--upgrade` and `--launchd-slot=primary|alternate` arguments keep their existing handoff and launchd startup modes.

The server then initializes by loading config (never failing on the file — see [[server#Configuration#Startup fallback]]), creating a SessionManager and WorkspaceManager, then acquiring a singleton lock and binding the IPC socket. It acquires the singleton lock via flock on `server.lock`. The main loop uses `tokio::select!` over the IPC accept loop, handoff listener, and Ctrl+C signal.

### Local Admission

Local-socket admission is charged in two stages against three independent semaphores, so no class of connection can starve another (spec 017 US5-5).

[[crates/scribe-server/src/ipc_server.rs#start_ipc_server]] can only reserve a *pending* permit (`LOCAL_PENDING_CAP`, 64) when it accepts a stream, because a connection's class is unknowable until its first frame arrives; that permit is what bounds accepted-but-unclassified connections and the tasks they spawn. [[crates/scribe-server/src/ipc_server.rs#establish_client_window]] then exchanges it exactly once through [[crates/scribe-server/src/ipc_server.rs#LocalSlot#claim]]: a `Hello` — or a legacy no-`Hello` claim, still how `scribe-cli` connects — takes one of the 32 long-lived client slots (`MAX_CONNECTIONS`), and a one-shot transient action takes one of the 16 `MAX_TRANSIENT_CONNECTIONS` slots. The replacement permit is acquired before the pending one is released, so an exchange can never over-admit either pool. A full pool closes the connection, and the client pool logs the same "connection limit reached" refusal it always did.

Splitting the pools is what makes a hook burst survivable. Hook events arrive as transient connections ([[server#Hook Channel#Ingress]]), so while they shared one 32-slot semaphore a burst could hold every client slot and lock new windows out of the server; the client pool is also the only local class whose output queue can grow large, so it still bounds per-connection memory. Which first frames count as transient is decided by [[crates/scribe-server/src/ipc_server.rs#is_transient_first_frame]] — exactly the arms that answer at most one frame and register nothing.

A local first frame is read under `LOCAL_PRE_HELLO_TIMEOUT` (5 s). Every local caller writes immediately after connecting, so a still-silent connection is an abandoned or half-open dialer sitting on a pending slot; reads after the first frame stay untimed, since an idle window is legitimate. Remote transports keep their own caps and their own idle timeout — see [[server#Remote Control#Accept Path]].

### Frame Error Policy

The server skips an undecodable MessagePack payload only after the framing layer has consumed that payload completely and preserved alignment.

Both [[crates/scribe-server/src/ipc_server.rs#establish_client_window]] and [[crates/scribe-server/src/ipc_server.rs#run_client_message_loop]] then read the next frame, so one incompatible or corrupt message does not discard an otherwise usable connection. Framing I/O failures, oversized lengths, and timeouts still close because the stream may be incomplete or its next boundary unknown. Remote transport preambles are a deliberate fail-closed exception before authorization. See [[protocol#Protocol#Transport#Frame Format]].

The split between the two cases is not restated at each site: all three long-lived readers, including [[crates/scribe-server/src/mirror_stream.rs#serve]], take it from [[crates/scribe-common/src/framing.rs#read_frame]], whose `Frame::Undecodable` is the skippable case and whose `Err` is the closing one ([[protocol#Transport#Frame Format#Undecodable frames keep the stream aligned]]). `the_message_loop_reads_past_frames_it_cannot_decode` in [[crates/scribe-server/src/ipc_server.rs]] sends an unknown message type and a known one with an unreadable body, and requires the request behind them to be answered.

### Frame Policy Tables

Each per-variant decision about a client frame is one exhaustive match, so a new `ClientMessage` variant does not compile until every table has classed it.

[[crates/scribe-server/src/ipc_server/message_policy.rs#route]] names the dispatcher [[crates/scribe-server/src/ipc_server.rs#dispatch_message]] hands a frame to; a frame that is only ever a first frame is logged and dropped there. [[crates/scribe-server/src/ipc_server/message_policy.rs#guard]] says what dispatch checks of the sender first: nothing, membership of the window for a remote sender, control of the window, or control plus ownership of the session the frame names, with an input generation for typed and pasted input. [[crates/scribe-server/src/ipc_server/message_policy.rs#first_frame]] says what a local connection that opens with the frame becomes: a one-shot transient action, a refusal, or a legacy claim that registers a window. [[crates/scribe-server/src/ipc_server/remote_policy.rs#remote_access]] is the fourth table.

The membership class exists because a remote connection keeps its window id and its attached sessions after it loses the window, displaced by a takeover or welcomed to a window another controller holds without being registered. A workspace close, a session move, a reported layout, a tab mirror and a clipboard answer are dropped from such a peer; [[crates/scribe-server/src/ipc_server.rs#connection_may_attach]] is the test, as it is for attaching sessions. A local sender is not checked.

So are the five frames that describe a window or add to it: `ListSessions`, `Subscribe`, `RequestSnapshot`, `RequestBeadsBoard` and `CreateWorkspace`. They were served to any remote connection holding the window id, which told a displaced peer the window's sessions, directories and board, let it create workspaces, and gave it the current screen of any session it had once attached: `RequestSnapshot`'s own check is the connection's attachment to the session, which a displaced connection still has until its sinks are taken out, a step behind the change to the share. The desktop client cannot miss them. It sends `ListSessions` once per connection, straight after `Hello` and before it knows where it landed; every way a peer leaves a share (a takeover, a redial onto a held window, a switch back to single control, the owner of a shared window disconnecting) queues `WindowTakenOver` to it first, and from that frame on [[crates/scribe-client/src/remote_connection.rs#RemoteGate#admit]] drops every reply but the probe's `WindowList`, `WindowClosed`, `QuitRequested` and a disconnect. Its watchdog takes `WindowTakenOver` as the whole inventory, and the rejoin test reads only `WindowList` rows. `ListWindows`, which that probe sends, is deliberately left unguarded.

The owner disconnecting was once the exception: guests of the share got only `ShareEnded { OwnerClosed }`, kept their sinks, and went on asking a window that no longer answered them. Every way a share ends under its remotes now goes through [[crates/scribe-server/src/ipc_server.rs#end_share_for]], which sends `ShareEnded`, then `WindowTakenOver`, and takes out their sinks and any tab mirror they had open ([[server#Remote Control#Sharing#When the owning machine's view goes]]). A mirror request still being handled then is checked again once its viewer is in ([[crates/scribe-server/src/ipc_server.rs#end_mirror_opened_too_late]]), and a tab that moves to another window ends the mirrors the window it left had of it ([[crates/scribe-server/src/mirror_stream.rs#viewer_lost_session]]). A takeover is not such an end but a change of hands: [[crates/scribe-server/src/ipc_server.rs#release_displaced]] sends `WindowTakenOver` alone and takes out the same.

The sub-dispatchers still end in a logging arm, reached only by a frame routed to one without a handler arm. Who may type in a shared window stays in [[crates/scribe-server/src/ipc_server.rs#share_connection_may_type]], because it depends on the share's mode and the sender's identity as well as the frame; workspace and tab transfers ask [[crates/scribe-server/src/ipc_server.rs#share_connection_may_manage]] instead of building a frame to ask with.

### Connection Capabilities

What a connection advertised in `Hello` is one bit set in one place: [[crates/scribe-server/src/ipc_server/capabilities.rs#ConnectionCaps]], stored once on the connection's output queue.

[[crates/scribe-server/src/ipc_server/capabilities.rs#ConnectionCaps#from_hello]] names every `Hello` field, so a new one does not compile until it is mapped to a [[crates/scribe-server/src/ipc_server/capabilities.rs#Cap]] or ignored. The word is atomic because output fan-out reads it inside a std lock; a window share reads the same word through its participant's writer ([[crates/scribe-server/src/ipc_server.rs#Participant#caps]]), so the bits follow the connection across a takeover and no copy can go stale. A connection that never sends `Hello` has none.

One bit is not taken at the peer's word. [[crates/scribe-server/src/ipc_server/capabilities.rs#ConnectionCaps#served_to]] clears `ProgramResume` for a remote connection before the word is stored, because a resume command stays on this machine ([[server#Program Resume#Records and their owners]]).

Frames an older client cannot decode are downgraded or withheld in [[crates/scribe-server/src/ipc_server/output.rs#OutputSink#compatible_message]] as they are queued, so a sender does not check a capability first. The image-renderer capability is a feature set narrowed by the master switch, and keeps its own word on the queue.

### Upgrade Path

When launched with `--upgrade`, the server restores handoff state and received file descriptors from the old instance instead of starting fresh.

The IPC socket is already bound by the time restoration starts — the handoff claims it before acknowledging (see [[server#Server#Handoff#Socket Takeover]]) — so clients that dial during the restore queue in the kernel backlog rather than meeting a refusal. Both startup paths hand an already-acquired listener to [[crates/scribe-server/src/main.rs#run_server_loop]], which no longer binds anything itself.

It rebuilds the session and workspace managers, filtering workspace and window membership against the received live-session set so stale IDs from older servers are dropped before serving. Nothing before the handoff can fail on `config.toml`, and [[crates/scribe-server/src/session_manager.rs#SessionManager#restore_at_startup]] gives each restored session the loaded config (see [[server#Configuration#Startup fallback]]). An empty-workspace payload or any dropped sessions are logged at WARN with counts by [[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#restore_from_handoff]].

An upgrade server has no durable stdio of its own — Debian `postinst` redirects it to a state-dir `upgrade.log`, while the macOS LaunchAgents use `/dev/null` — so `--upgrade` startup mirrors tracing into `server.log` under the app state dir via [[crates/scribe-server/src/main.rs#open_server_log_file]], rotated once to `server.log.1` when it exceeds 8 MiB.

`upgrade.log` stays the successor's stdio for the rest of its life, so `postinst` truncates it at spawn instead of deleting it after the ready check. Deleting it left the new server appending to an unlinked tmpfs inode. It is only the watchdog's fallback channel now; the primary one is the status file described under [[server#Server#Handoff#Installer status file]].

## Agent API

The server adapts its authoritative PTY, workspace, window-share, and automation state into one-shot local agent calls without adding a listener or registering an agent window.

[[crates/scribe-server/src/ipc_server.rs#is_transient_first_frame]] classifies `AgentRequest` with the bounded transient pool. [[crates/scribe-server/src/ipc_server.rs#handle_transient_agent_request]] sends one immediate `AgentRequestAccepted` frame when the request opts into progress acknowledgement and can park for consent or wait for action completion, then supplies registry and client seams to [[crates/scribe-server/src/agent_api/mod.rs#dispatch]] and sends the terminal `AgentResponse` before the socket closes. This keeps the CLI's 3-second old-server detector separate from the 5-minute prompt and 1-minute action budgets. Agent traffic never attaches a session, claims a `WindowId`, resizes a PTY, or enters a remote transport.

### Admission and capability policy

Every request is admitted; every operation except `Capabilities` is policy-authorized before protected target or session lookup.

Prompt delivery may resolve caller orientation to choose a window, but capture, target-session, and action execution seams remain after authorization.

[[crates/scribe-server/src/agent_api/mod.rs#AgentApiState]] admits four concurrent calls. `WriteInput` byte length is checked before admission can raise a prompt; excess requests return typed `Busy`, and oversized input returns `TooLarge` without touching a session or client.

[[crates/scribe-server/src/agent_api/policy.rs#AgentPolicyEngine]] resolves `Deny`, `Allow`, or `Prompt` per capability. A live `origin_session_id` routes a prompt only to its owning window's capable local client; if that window cannot render it, prompt mode denies rather than using another window. Originless or stale callers use the deterministic capable-window fallback. Prompt mode otherwise denies when no local `agent_api` client exists, issues one correlated prompt, and parks up to 64 same-key requests behind it. The key is caller-supplied agent label, capability, and target. Decisions are reused for the configured burst window; timeout denies; `AlwaysAllow` and `AlwaysDeny` update only the matching in-memory axis.

The engine holds no writer references, so it publishes withdrawn prompt ids on an unbounded stream that [[crates/scribe-server/src/ipc_server.rs#spawn_agent_prompt_dismiss_forwarder]] takes once at startup and broadcasts as `AgentPromptDismiss` to every capable local window — the same layering as the activity forwarder. A prompt is withdrawn on timeout, on policy refresh, and when its last waiter drops. Expiry and last-waiter cancellation leave a short-lived `prompt_id` tombstone: a decision that raced the withdrawal still applies `AlwaysAllow`/`AlwaysDeny` to its capability axis, while no waiter is signalled and no burst decision is cached. Once-only decisions on a tombstone are no-ops.

Display context stays out of the engine. [[crates/scribe-server/src/ipc_server.rs#AgentPromptDelivery]] resolves the origin session's title, cwd and task label and a human target description — target session title and cwd, or action name and window — when the prompt is actually sent, so `PromptKey` and burst parking are unchanged and a request policy never prompted for reads no session state.

`ConfigReloaded` projects the fresh `[agent_api]` table through [[crates/scribe-server/src/config.rs#project_config]] and [[crates/scribe-server/src/agent_api/mod.rs#AgentApiState#refresh_policy]]. Refresh cancels pending prompts, withdraws their dialogs, and clears existing tombstones so a late decision cannot overwrite the config just loaded; it takes effect on the next call without restarting the server. An all-`Deny` policy also releases held activity leases; it is the off state, not a separate master switch.

### World and siblings

Metadata reads copy one coherent, allowlisted view from the live-session, window-share, and workspace registries.

[[crates/scribe-server/src/agent_api/world.rs#capture]] takes read guards in the order live sessions, window shares, workspace manager, stamps one `snapshot_id` and capture time, then releases the guards before DTO formatting. Windows reuse `ListWindows` workspace names, session counts, connection state, sharing mode, and participant count. Session copies include only identity, title, CWD, provider/state, task label, context fill, and tab id; retained prompts, conversation ids, model/tool/agent metadata, environment envelopes, and participant identities never enter the capture type.

`World` returns every window, workspace, and live session server-wide. A matching `origin_session_id` marks exactly one session as `is_caller`; a missing or stale origin marks none. `Siblings` filters the same captured snapshot to the origin session's window and returns typed `NotFound` when the origin is absent or stale.

The dispatcher applies [[protocol#Agent Control Request Family#Negotiation and compatibility|request-level background-wait compatibility]] to the copied reply before response sizing and audit logging. Old callers receive `Processing` without changing retained session state; capable callers receive `WaitingForBackground`. The [[test#Agent Control Surface#Background wait snapshot compatibility|socket regression]] covers both snapshot operations without a Hello handshake.

#### Sessions name their tab

Each world session carries `tab_id`, the root session of the strip tab it is or is a pane of, so a pasted `scribe://tab/` reference finds every pane of its tab.

[[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#tab_for_session]] reads it from the session's window tree as last reported: a leaf's `session_ids` are tab roots and the parallel `pane_trees` hold their panes. [[crates/scribe-server/src/agent_api/world.rs#capture]] fills it under the workspace-manager guard it already holds. A session no report names yet gets no `tab_id` rather than a guessed one.

### Screen reads

Screen reads copy only the requested viewport and bounded trailing scrollback while holding the terminal lock, then normalize text after releasing it.

[[crates/scribe-server/src/agent_api/text.rs#copy_rows]] excludes alternate-screen history and copies characters, spacer state, and soft-wrap state only. [[crates/scribe-server/src/agent_api/text.rs#format_rows]] joins soft wraps, preserves hard breaks, trims blank tails, skips wide-character spacers, keeps OSC 8 labels without URIs, replaces each image-placeholder run with `[image omitted]`, and cuts at a UTF-8 boundary under `max_response_bytes`, setting `truncated` when content is dropped.

The reply includes session id, title, CWD, logical line count, capture time, and snapshot id. Policy is evaluated before the live-session lookup, so `Deny` returns no content bytes; an approved missing session returns `NotFound`.

The configured `max_response_bytes` caps only the text field, so [[crates/scribe-server/src/agent_api/mod.rs#enforce_serialized_response_ceiling]] re-measures the complete serialized `ServerMessage::AgentResponse` and re-truncates screen text at UTF-8 boundaries until the whole reply fits the hard 256 KiB `AGENT_MAX_RESPONSE_BYTES_CEILING`, marking `truncated`. A screen reply whose metadata alone exceeds the cap becomes typed `TooLarge`.

### Actions and input

Mutation calls reuse existing window action handlers and live PTY writers, adding policy and completion semantics rather than a second implementation.

`DispatchAction` maps every `AutomationAction` exhaustively to either `DispatchAction` or `DispatchDestructiveAction`; close-pane, close-tab, and update-dialog actions use the destructive gate. [[crates/scribe-server/src/ipc_server.rs#run_agent_action]] accepts an explicit connected window or the sole connected window, returns `AmbiguousTarget` when omission cannot select exactly one, and waits for `RunActionCorrelated` completion. Queue refusal, timeout, or client disconnect becomes `ActionFailed`; successful session-creating actions return the created session id.

#### Focus resolves the session's window

A focus-session action with no window targets the window that holds the session, so a tab reference reaches its tab from any caller, window, or process.

[[crates/scribe-server/src/ipc_server.rs#resolve_action_window]] runs before window selection on both the transient `DispatchAction` path (the `scribe action` CLI and clicked tab links) and the agent path. An explicit window still wins. A session no window holds fails as a transient `Error` or the agent's `NotFound` rather than guessing a window. Every other action keeps the sole-window rule and `ambiguous_target`. The target client raises its window after running a server-dispatched `FocusSession`, as the action's contract says.

Agent writes are bounded before prompting, authorized once, and acknowledged only after the complete PTY write. [[crates/scribe-server/src/agent_api/mod.rs#write_agent_input]] appends exactly one carriage return only when `submit` is true and awaits `write_all`; an absent live session returns `NotFound` and write failure returns `ActionFailed`.

### Activity leases

Per-session activity uses reference-counted leases so overlapping calls cannot clear another call's visible state.

[[crates/scribe-server/src/agent_api/activity.rs#AgentActivityTracker]] emits one active edge on the first lease and one inactive edge after the last release plus the configured dwell. Reacquisition during dwell cancels the pending clear; caller teardown can release only that caller's leases, while an all-`Deny` refresh releases all leases.

`ReadScreen` and `WriteInput` hold leases for their named session, and authorized actions hold one under the origin rules in [[server#Server#Agent API#Action activity leases]]. [[crates/scribe-server/src/ipc_server.rs#spawn_agent_activity_forwarder]] resolves each transition to the session's window and sends `AgentActivity` only to participants that advertised the `agent_api` capability bit.

The tracker speaks only on an edge, and a connection starts from no indicators. So after every `SessionList` it answers, [[crates/scribe-server/src/ipc_server.rs#replay_agent_activity]] replays the active edge for the window's sessions through [[crates/scribe-server/src/agent_api/activity.rs#AgentActivityTracker#rebroadcast_active]], the call a workspace transfer already makes. A client that reconnects mid-call used to show nothing until that lease ended and another began. The replay reaches every capable participant of the window; one that already shows the indicator ignores it.

### Metadata-only call audit

Every completed call emits one named `agent_call` event on target `scribe::agent_api`.

Prompted calls remain inside the same dispatcher invocation, so prompt resolution cannot create a second record. The event contains only `agent_label`, capability, target kind and id, decision, and `response_bytes`.

Target kind is constrained to `server`, `window`, or `session`; no request body, reply body, error text, or terminal text is recorded. `response_bytes` is the named-MessagePack byte length of the `ServerMessage::AgentResponse` body that the socket writer serializes, excluding the 4-byte frame-length prefix described by [[protocol#Protocol#Transport#Frame Format]].

### Action activity leases

Authorized agent actions derive visibility only from explicit request semantics.

After policy authorization and unambiguous target-window resolution, `FocusSession` uses its explicit session id; every other action uses `origin_session_id` only while that session still belongs to the target window. An absent, stale, or cross-window origin leaves the action sessionless rather than guessing from a multi-region window tree.

[[crates/scribe-server/src/ipc_server.rs#run_agent_action]] acquires the shared per-session activity lease before queuing `RunActionCorrelated` and retains it through correlated completion, failure, disconnect, or timeout. Dropping it then follows the same configured dwell and overlapping refcount rules as screen reads and input writes. Policy-denied and ambiguous actions acquire no lease and emit no activity transition.

## Sessions

Each PTY session is represented by a  during creation and a LiveSession during active operation.

### Session Creation

The SessionManager creates sessions through alacritty_terminal's PTY spawner, wrapping the master fd in an  for epoll-driven async I/O. A maximum of 256 concurrent sessions is enforced; fresh creates stop at 253 or lower, per [[server#Server#Sessions#Session Creation#Open-file budget]].

[[crates/scribe-server/src/ipc_server.rs#handle_create_session]] carries optional structured AI launch intent into [[crates/scribe-server/src/session_manager.rs#SessionLaunchRequest]]. The server owns argv construction and takes the provider hint from the structured field; the client never builds a command string.

#### AI tabs are plain tabs that run through their shell

An AI tab is not its own session class. [[crates/scribe-server/src/session_manager.rs#build_launch_shell]] owns the whole decision: the ordinary [[crates/scribe-server/src/session_manager.rs#build_shell]] argv with [[crates/scribe-server/src/session_manager.rs#tool_exec_args]] appended, so the provider inherits exactly what a plain tab inherits.

That means the same [[crates/scribe-common/src/shell.rs#default_shell_program|default shell resolver]], the same integration attachment (bash `--rcfile`, zsh `ZDOTDIR`, fish `XDG_DATA_DIRS`), and the same startup files every other tab reads. Only an interactive `-c` command is added. Every provider runs in normal shell command position and then exits the shell with its status. This is necessary because Bash treats a provider name in `exec <provider>` as an `exec` argument, bypassing same-named functions and aliases from the rc file. The status exit still ends the session and closes the tab when the provider exits rather than dropping the user at a stray prompt. An AI tab also cannot resolve a different `PATH` than the tab beside it — the earlier design launched a login shell, which on bash reads only the first of `.bash_profile` / `.bash_login` / `.profile` and therefore missed `~/.bashrc`, where most users keep `PATH`; a provider that was on `PATH` in every plain tab was then a command-not-found command that killed the AI tab on sight.

Zsh, fish and PowerShell carry one exception in the appended command. PowerShell's `-Command` leaves no room for the integration script that applies the restored environment, so the command applies it. The other two schedule their restore-delta apply for the first `precmd` so it lands after user rc, and an AI tab runs its provider before any prompt, so the `-c` command consumes and deletes the staged delta itself — still after rc, still before the provider, satisfying spec-006 FR-008. Bash needs no equivalent because `scribe.bash` applies the delta inline while being sourced, which is already post-rc. Nushell takes `-e`, because no `-c` variant reads the user's config or the integration (its vendor autoload is REPL-only); `-e` runs the command after both, so wrappers, `PATH` and the restored environment are in place. A failing status is an error there and would leave a prompt, so [[crates/scribe-server/src/session_manager.rs#shell_command_with_exit]] catches it and exits with it. PowerShell speaks neither `-i` nor `exec`, so it runs the provider through `-NoLogo -Command` and drops the `-File` integration attachment, whose argument has to come last; pwsh exits when that command returns, so the tab still ends with the CLI even without an exec to replace the process. Prompt OSC marks, per-prompt env-delta emission, and baseline emission still install on an AI tab exactly as on a plain one — they simply never fire, because the shell exits before its first prompt. The server-injected absolute `SCRIBE_HOOK_HELPER` is independent of `PATH` ordering, so hook delivery does not depend on which flavor a profile puts first. If the requested AI binary is absent, the shell prints its normal command-not-found diagnostic and the tab exits; no separate client error protocol is added.

#### Authoritative AI launch origin

`ai_launch_origin: Option<bool>` retains original typed launch intent, independently of observed AI identity. Fresh structured AI or legacy Pi intent is true; plain/custom commands are false, even when their binary names a provider.

[[crates/scribe-server/src/session_manager.rs#SessionManager#prepare_session_launch]] captures normalized intent before consuming launch fields. PreparedSessionLaunch, ManagedSession and [[crates/scribe-server/src/ipc_server.rs#start_session]] carry it into LiveSession. SessionCreated, SessionInfo and [[crates/scribe-server/src/ipc_server.rs#LiveSession#prepare_attach_data]] expose that same value; the attach acknowledgement never re-derives it from hints. Provider observations, attention dismissal and explicit AI clear cannot mutate it. Invoke-then-exit shell wrappers and genuine SessionExited cleanup remain unchanged.

The optional named fields require no protocol version or capability change. Missing metadata means unknown, not a shell-tool inference. A downgrade can lose metadata; only independently retained client launch intent can protect an unknown old-peer session. See [[client#Client#GPUI Client Spike#Tab Strip And Key Dispatch#Launch-only suspend protection]].

#### Tool tabs are plain tabs that run through their shell

A launch-only [[protocol#Protocol#Client Messages#Session Lifecycle#Launch-only tool intent|ShellTool]] tab reuses that same path rather than adding a third session class.

[[crates/scribe-server/src/session_manager.rs#launch_exec_command]] is the only fork: structured AI intent yields the provider command with its resume arguments, while `ShellTool::Pi` yields the same shell-specific `pi; exit <status>` form as a fresh structured Pi. A Pi resume becomes `pi --session '<file>'`; one that names no file is a fresh `pi`, because `--session` cannot stand without its value. Neither yields `None` for the untouched plain-tab argv. Whatever it returns is a string, so [[crates/scribe-server/src/session_manager.rs#build_launch_shell]] and [[crates/scribe-server/src/session_manager.rs#tool_exec_args]] cannot tell a fresh structured Pi tab from a legacy tool tab: both preserve the integration attachment, zsh/fish restore-delta consumption, Nushell `-e` form, and PowerShell `-NoLogo -Command` fallback.

[[crates/scribe-server/src/session_manager.rs#SessionLaunchRequest#normalize]] makes structured intent authoritative before shell detection: AI clears both `shell_tool` and legacy `command`, while `shell_tool` clears `command`. The resulting precedence is `ai_launch > shell_tool > command`, so an arbitrary simultaneous command cannot replace the host shell executable or receive structured provider arguments. A [[server#Server#Program Resume#Running a resume command|resume command]] outranks all three. The binary name comes from the [[crates/scribe-common/src/protocol.rs#ShellTool]] variant rather than the wire, so no client-supplied text reaches the shell command string.

The legacy shell-tool request itself still carries no conversation or resume mode, but Pi is now a user-visible [[crates/scribe-common/src/ai_state.rs#AiProvider]]. Ambient command detection recognizes the `pi` binary, structured Pi hook events can promote the live session into the shared AI-state pipeline, and Pi uses the same preserved-scrollback gate as the other visible providers. A structured Pi launch resumes by session file; the legacy shell-tool request never does.

After normalization, [[crates/scribe-server/src/session_manager.rs#ResolvedShell#for_request]] preserves legacy explicit commands and otherwise uses the host's env-first [[crates/scribe-common/src/shell.rs#default_shell_program|default shell resolver]], while [[crates/scribe-server/src/session_manager.rs#build_shell]] keeps bash `--rcfile`, zsh `ZDOTDIR`, fish/nushell vendor autoload, and PowerShell `-File` integration. Feature 018 briefly made AI tabs a second session class with their own login-shell resolution and script gates; unifying them back onto this one path deleted that resolver, the `SCRIBE_AI_TAB` mode in all three integration scripts, and the per-shell pre-exec preambles. Resident shells keep the prompt and env-capture hooks a provider tab never reaches, so nothing was lost by sharing the path — the AI or tool tab exits before running them.

Typed tool identity follows the same retention spine as AI hints: `PreparedSessionLaunch` → `ManagedSession` → `LiveSession`, then `SessionInfo` for warm client reconstruction and `HandoffSession` for server replacement. The handoff field is additive with `#[serde(default)]`; restore chooses AI metadata first, then `ShellTool`, then shell, matching client reconstruction.

That cap is a semaphore, not a map length. [[crates/scribe-server/src/session_manager.rs#SessionManager#create_session]] takes a [[crates/scribe-server/src/session_manager.rs#SessionSlot]] permit before it spawns the PTY, and the permit rides on the session into its LiveSession registry entry, so a slot is returned exactly when the session is dropped on a close path — the SessionManager's own map is only a staging area and its length never counted anything. Because the take is a single non-blocking `try_acquire`, a burst of concurrent creates admits exactly the number of free slots and every loser gets the typed `SessionLimitReached` variant of [[crates/scribe-common/src/error.rs#ScribeError]] immediately instead of queueing behind an unrelated session's close. Handoff-restored sessions take slots the same way, so a hot reload cannot restart the budget from zero.

#### Open-file budget

The session cap is backed by descriptors: at startup the server raises its soft `RLIMIT_NOFILE` to what the cap needs, then sizes the cap for fresh creates from the limit it ends up with.

A fresh session holds about six descriptors (the `Pty` master, both ends of its SIGCHLD pipe, the reader's clone, the resize duplicate, and a pidfd on Linux), so 256 sessions need roughly 1,800 against default soft limits of 1024 under a systemd user unit and 256 under launchd. Exhaustion did not surface as a refused create but as `EMFILE` wherever the next descriptor was needed. [[crates/scribe-server/src/fd_budget.rs#raise_nofile_limit_for_sessions]] lifts the soft limit to [[crates/scribe-server/src/fd_budget.rs#wanted_soft_limit]] (a 256-descriptor reserve plus six per session), never past the hard limit and never downward, and logs the resulting budget. [[crates/scribe-server/src/fd_budget.rs#session_cap]] then derives the cap from the actual limit, so where the hard limit is too low the next create gets the typed `SessionLimitReached` carrying the effective limit.

The raise stops at what the cap needs instead of going to the hard limit because shells inherit it: the PTY spawner has no hook to reset limits in the child, so `ulimit -n` in a Scribe terminal reports the raised value (about 1.8k). That is a deliberate trade for a cap that holds.

The cap for creates is also at most 253 ([[crates/scribe-server/src/handoff.rs#MAX_HANDOFF_FDS]]): the handoff passes every PTY fd in one `SCM_RIGHTS` message and Linux refuses more than 253 per message, so a 254th session could never be upgraded hot. [[crates/scribe-server/src/session_manager.rs#SessionManager#with_session_cap]] applies the cap to creates only. Restored sessions are kept whatever the cap, because refusing a running session would end it; they count as live, so creates wait until the total is back under it.

[[crates/scribe-server/src/session_manager.rs#PreparedSessionLaunch#into_managed_session]] wraps the spawned `Pty` in its [[crates/scribe-server/src/pty_guard.rs#PtyGuard|PtyGuard]] before the first descriptor allocation that can fail, so running out of fds mid-create tears the child down off-worker instead of blocking a runtime worker in `waitpid`.

Environment variables are set to TERM=xterm-256color, COLORTERM=truecolor, and TERM_PROGRAM=Scribe on top of the server process environment. On macOS, launchd starts the server with only `/usr/bin:/bin:/usr/sbin:/sbin`, so [[crates/scribe-server/src/session_manager.rs#build_pty_options]] floors every session's PATH through [[crates/scribe-server/src/session_manager.rs#path_with_macos_baseline]]: both Homebrew prefixes (`/opt/homebrew/bin` for Apple Silicon, `/usr/local/bin` for Intel) are prepended when absent — matching `brew shellenv` ordering — and the system directories appended; non-empty inherited entries keep their order, while empty entries (POSIX implicit-cwd, e.g. `::` or a leading/trailing `:`) are deliberately dropped as a safety measure. This single funnel covers plain, AI, and SSH-local sessions, so shells without login-profile emulation (fish, nushell, PowerShell) still get a Homebrew-capable baseline; it is one of three PATH layers, alongside the launchd plist `EnvironmentVariables` and the bash/zsh in-shell login-profile emulation. Scribe deliberately spawns non-login shells (bash integration rides `--rcfile`, which login bash ignores) and emulates login sourcing inside the integration scripts instead of capturing a login-shell environment up front. On Linux,  refreshes the user systemd manager's GUI session variables before starting the service so new PTY sessions inherit working clipboard/display access. Packaged user services are enabled under `graphical-session.target`, not `default.target`, so display-manager autostart waits until DISPLAY/XAUTHORITY are available.

New and handoff-restored terminal cores are created with kitty keyboard protocol enabled, so alacritty_terminal can answer Codex and shell keyboard-mode probes (`CSI ? u` and related mode updates) through the normal PTY write-back path.

### Session Activation

Sessions move from the SessionManager (pending) to the LiveSessionRegistry (active) via `activate_pending_sessions`. Each activated session gets a PTY reader task spawned.

### Retained Session Metadata

[[crates/scribe-server/src/session_meta.rs#SessionMeta]] is the metadata a session keeps for reconnect, `SessionList` and the next handoff, held as one value by `ManagedSession` and `LiveSession`.

It holds the shell name, titles, task label, working directory and its source, remote context, AI state, provider hint, launch origin, tool identity, prompt history and cell size. [[crates/scribe-server/src/ipc_server.rs#start_session]] moves it whole, and destructures `ManagedSession` exhaustively so a new field cannot be dropped on the way into the registry. The env coordinates stay outside it: they are routing that a re-home rewrites.

The wire structs keep their flat named-map shape, so the mappings are the only places a carried field is spelled out, and they sit side by side: [[crates/scribe-server/src/session_meta.rs#SessionMeta#from_handoff]] (legacy Codex label fallback, the restored-CWD authority rule, the one-pixel cell clamp), [[crates/scribe-server/src/session_meta.rs#SessionMeta#to_handoff]] and [[crates/scribe-server/src/session_meta.rs#SessionMeta#session_info]] (legacy label mirror, effective provider as the hint). [[crates/scribe-server/src/session_meta.rs#SessionMeta#effective_ai_provider]] is the single statement of "live AI state's provider, else the launch hint". Adding a retained field means the struct, the wire struct it travels in, and those mappings; the golden handoff bytes pin the result.

### PTY Reader Task

The reader task runs three processing paths per read cycle: raw byte forwarding, ANSI processing through the alacritty_terminal state machine, and metadata extraction via the OSC interceptor.

Terminal-image chronology is observed inside the ANSI path, not by replaying
PTY bytes through a second parser. A delegating handler forwards every callback
to the same real `Term` and records only cursor, saved cursor, deferred wrap,
screen, margin, mode, dimension, scroll, and erase facts. Completed graphics
boundaries may split one processor feed, but every byte is still consumed once.
Image-state rejection uses one full-span delegating feed because no trustworthy
graphics cuts committed. Synchronized-update timeout flushes also use the
delegating handler, but publish state/effects without claiming a new byte span.

The session's payload-free observer is also carried by attach and live resize
handles. Every production resize observes the real post-resize `Term`, whose
Alacritty path resizes active and inactive grids together, before publishing an
internal both-grid resize effect. Inactive cursor facts become unavailable
until that grid is activated and read from the real `Term`; dimensions remain
exact for both grids. No image update is fanned out at this stage.

The read is raced against a per-session cancellation signal, and the task's `JoinHandle` is retained instead of discarded. Both live on the session's [[crates/scribe-server/src/session_exit.rs#SessionExitGate|exit gate]], shared by the `LiveSession` and the reader. The gate exists because the PTY master fd is duplicated three ways — the reader's `AsyncPtyFd`, the resize fd, and the `Pty` parked on the `LiveSession` — so dropping any one of them never delivers EOF. A child that ignores SIGHUP (`trap '' HUP; sleep inf`) would otherwise park the reader on a `read()` that can never complete, with no handle left to stop or bound it. Every select arm is cancel-safe, so losing the race never drops a wakeup or a byte. The same select carries the handoff pause request; see [[server#Server#Handoff#Reader Pause]].

The gate also holds the exactly-once exit funnel. Reader EOF, a reader read error, reader cancellation, an explicit `CloseSession`/`CloseWindow`, and the child-exit watcher all call [[crates/scribe-server/src/ipc_server.rs#finalize_session_exit|one idempotent finalizer]]; a claim on the gate under the session’s sink lock elects exactly one of them to emit `SessionExited` and unwire the session from the live registry, the attachment set, and the workspace manager. The winner revokes attachments under that lock but keeps the sinks for delivery, then releases the lock before awaiting cleanup. A close racing the child's own death therefore neither double-emits nor drops the notification. The end of the master stream only proves that every slave fd closed, which a live child can do on its own, so when a child-exit watcher is armed it is the authoritative emitter and the reader yields to it; handoff-inherited sessions arm no watcher and keep that path with `exit_code: None`. Both stream endings count: Linux answers a read on a master whose last slave closed with `EIO` rather than a zero-length read, so the ordinary "the shell exited" case reaches the reader as an error, not an EOF.

A panic in the reader loop takes the same funnel. [[crates/scribe-server/src/ipc_server.rs#pty_reader_task]] catches it, logs it and finalizes as it does for any other stop. The loop runs the terminal emulator, the graphics framer and the reply formatters over whatever the program prints, and a panic there used to end the task with nothing else told: the session stayed registered with nobody draining its PTY, a frozen pane until the user closed it or the program died. The reader does not yield to an armed child-exit watcher in this case, because the child is usually still alive and no exit is coming for the watcher to report. The funnel publishes `SessionExited` and removes the registry entry with its session slot. For a session this server spawned, removing the entry tears its `Pty` down, which sends SIGHUP. A handoff-restored session has no `Pty` and the funnel signals nothing, unlike a close: its program is hung up by the kernel once the last master fd closes, as the reader's state drops. The server's other long-lived tasks are not supervised.

Winning that CAS also cancels the reader, because the winner is not always a path that already did. Both close handlers cancel their gates themselves, but the child-exit watcher finalizes a session whose reader can still be parked on a `read()` that will never complete: a descendant that inherited the slave fd keeps the master alive long after the child it belongs to is gone, which is exactly why exit detection cannot ride on the stream ending. Left running, that reader outlives its registry entry, feeding a `Term` and sinks nobody can reach — and it spins, because the only sender on its OSC 52 command channel lived on the `LiveSession` the finalizer just dropped and a closed receiver completes instantly and forever. The clipboard arm [[crates/scribe-server/src/ipc_server.rs#next_clipboard_command|parks]] once that channel closes rather than completing, which also quiets the stretch between a `CloseWindow` removing its sessions and its post-reply cancel.

That watcher is a per-session [[crates/scribe-server/src/child_watch.rs#ChildExitWatcher|pidfd wait]], opened at spawn and armed before the reader task starts so a child that dies immediately still finds the funnel pointed at it. When the pidfd becomes readable the watcher *peeks* the wait status with `waitid(..., WNOWAIT)` instead of reaping it: the child stays a zombie, its PID cannot be recycled underneath a later `kill`, and `Pty::Drop`'s blocking `waitpid` still owns the reap. A normal exit and a signal death travel in separate `SessionExited` fields, so a `SIGKILL` is never read back as a status. The watcher waits for the reader to finish draining before it emits, bounded at two seconds, because the child's death and its last write are independent wakeups and a client that retired the pane first would lose the tail output; the bound only bites when a descendant inherited the slave fd, where the reader may never see EOF at all. Sessions with no pidfd — handoff-inherited children, whose child predates this server process, and any platform without `pidfd` — arm nothing and stay on the EOF path.

The `Pty` itself is never dropped inline. `LiveSession` parks it in a [[crates/scribe-server/src/pty_guard.rs#PtyGuard|PtyGuard]], and every path that ends a session — both close handlers and the finalizer's registry removal — hands it to [[crates/scribe-server/src/pty_guard.rs#PtyGuard#teardown|teardown]], which moves the `Pty` onto the blocking pool. `Pty::Drop` still does the SIGHUP and the `waitpid`, but now off every Tokio worker and after every lock is released; `CloseWindow`, which used to run it under the global live-session write guard, collects the guards inside that guard and tears them down outside it. A child that ignores SIGHUP therefore parks one blocking-pool thread instead of a worker and the registry. Dropping a guard nobody tore down takes the same off-worker route, so a missed call site degrades to a late reap rather than a stall.

That parked thread is bounded as well, because moving an unbounded `waitpid` off the workers does not shorten it. Every teardown arms a watchdog that escalates to SIGKILL once [[crates/scribe-server/src/pty_guard.rs#TEARDOWN_KILL_GRACE|two seconds]] have passed with no reap, and on Linux it signals through a pidfd opened before the drop, so a kill that races the reap goes stale rather than landing on a recycled PID. The watchdog is a plain OS thread rather than a blocking-pool task because the moment it matters most is runtime shutdown, where a queued task is dropped instead of run and the `Pty` is dropped inline on the very thread doing the shutting down.

Both close handlers commit under the live-session, share and workspace write guards, acquired in that order. [[crates/scribe-server/src/ipc_server.rs#take_for_close]] rechecks control and, for one session, that the window owns it, then removes ownership and registry entries and revokes attachments before releasing the guards. It does not ask for an attachment: a client attaches only the tabs it shows, so closing a tab not opened since the client started used to do nothing. Such a closer has no sink for the exit to reach, nor has any window whose shell ends by itself in a tab it never showed. [[crates/scribe-server/src/ipc_server.rs#publish_exit_to_window]] therefore sends `SessionExited` to every participant of the window without a sink, once, from the exit funnel. An explicit close has unfiled the session by then, so it records on the exit gate the window and who was in it ([[crates/scribe-server/src/session_exit.rs#SessionExitGate#note_owed_exit]]). The funnel then tells only those still in the window, by sink or directly: a newcomer never saw the session, and one that left keeps a sink no detach could find. It asks the gate again after it has unfiled the session, because a close can take it out of the window while the funnel waits for the registry. In a shared window only the host's own clients or the sharing controller pass the control check, and those could attach the session first anyway. A refused close is logged at debug. Nothing waits on a process, network or disk while holding them. The close hands the `Pty` to the blocking pool and [[crates/scribe-server/src/session_exit.rs#SessionExitGate#join_reader_by|waits for the reader]] for at most two seconds. `CloseWindow` cancels every pane before joining any and shares one deadline across them.

Three walks over every live session stage under the registry guard and do any slow work after releasing it: [[crates/scribe-server/src/ipc_server.rs#detach_sessions]] does its sync sink and pacer work under the read guard and awaits nothing; [[crates/scribe-server/src/ipc_server.rs#serialize_live_for_handoff]] copies each session's metadata and clones its `Term`, commit-cursor, image-seam, and resize-fd handles via [[crates/scribe-server/src/ipc_server.rs#LiveSession#stage_for_handoff]], then locks each `Term` off-guard; [[crates/scribe-server/src/ipc_server.rs#apply_reload_to_sessions]] clones each session's `Term`, scrollback, and clipboard-command handles via [[crates/scribe-server/src/ipc_server.rs#LiveSession#stage_for_reload]] and applies a reloaded config with the guard released. Holding the registry across those awaits stalled every `Hello`, `CreateSession`, and close for the length of a disconnect, a whole handoff snapshot, or a config reload that met a `Term` busy building a replay.

Process shutdown runs the same cancel-and-bounded-join from [[crates/scribe-server/src/ipc_server.rs#shutdown_pty_readers|shutdown_pty_readers]], with one difference: it claims every exit CAS before cancelling, so the funnel each reader reaches is already taken and nothing is published — the IPC socket dies with the process, and the children are left to the `PtyGuard`s still parked on their sessions. A handoff exit skips it entirely and only defuses, because cancellation drives the funnel and the funnel would report `SessionExited` for panes the incoming server is about to keep serving. What follows the shutdown is bounded too: `main` ends the runtime with an explicit [[crates/scribe-server/src/main.rs#RUNTIME_SHUTDOWN_GRACE|five-second]] `shutdown_timeout` instead of letting `Runtime`'s drop wait on the blocking pool without one, so no blocking call still in flight — a child's `waitpid`, a keystore round trip, an interface scan — can hold the process open after `main` itself is done, and `just restart-server` and `--upgrade` inherit that ceiling rather than a stuck child's lifetime.

For supported AI coding sessions, an  strips `\x1b[3J` before forwarding PTY output to the client and the server's Term. Prompt text, attention/error states, and inactive markers start a scrollback trim epoch; the first suppressed clear captures the baseline after replay, and later suppressed clears in that epoch trim both Terms back to it before replaying the redraw bytes. This keeps committed AI transcript history while preventing inline AI redraws from piling duplicate frames into scrollback. Suppression emits no synthetic `ScrollBottom`, so a client scrolled into history keeps its viewed anchor. The old `/clear` bypass no longer exists.

A chunk those filters empty is dropped rather than framed. [[crates/scribe-server/src/ipc_server.rs#send_pty_output|send_pty_output]] returns early on a zero-byte slice, so a read that is exactly `\x1b[3J`, or one held entirely in a filter's partial-match state, costs no allocation, no serialize, no queue slot, and no coalesce or parse pass on any attached client. The guard sits at the single place `PtyOutput` frames are built, so it covers the injected-DECRST path too. Nothing downstream loses a cursor value: an empty chunk leaves the commit cursor where it was, and an accompanying `TrimScrollback` carries its own cursor value.

The server-side ANSI processor also honors VTE synchronized updates (`CSI ? 2026 h/l`). If a sync block remains open past the parser timeout, the reader task flushes the buffered bytes into the server's Term before polling again so snapshots, reconnect, and search do not lag behind buffered Codex output forever. The flush also delivers the titles and answers the queries those bytes held, which otherwise waited for the program's next output.

Normal session PTY output now forwards those raw sync markers to the attached client too. The server no longer strips `CSI ? 2026 h/l` on the live path; instead the client preserves each synchronized-update commit boundary from a single PTY chunk and drains them across redraws so inline Codex and any other DECSYNCUPDATES user can animate normally without diverging from the server's authoritative `Term`.

Metadata events trigger title, provider task label, CWD, AI state, prompt text, and bell updates. CWD changes also trigger workspace auto-naming and git branch detection.

Live sessions retain shell basename, OSC 0/2 window title, OSC 0/1 icon title, and provider task label independently. Blank title events clear only their source; provider exit clears stale task labels with the rest of its AI chrome.

A shell prompt returning (OSC 133 `A`) while mouse-reporting or focus-event modes are still active means the foreground program died without cleanup — e.g. a force-closed SSH session whose remote TUI never sent DECRST, which otherwise turns every mouse move into `\x1b[<…M` garbage echoed at the prompt until the user runs `reset`.  injects DECRST for the active modes (1000/1002/1003 protocols, 1005/1006 encodings, 1004 focus) into both the server Term and the client-bound `PtyOutput` stream, so attached clients stop forwarding mouse events and replay snapshots no longer restore the stale modes. Bracketed paste and application cursor/keypad are deliberately untouched (shells manage those across prompts), a lingering encoding bit alone does not fire, and a `CommandStart` (133 `C`) later in the same chunk suppresses the reset so a type-ahead-launched TUI that just re-enabled mouse reporting is not clobbered ().

#### Focus State On Reporting Enable

Focus reports become PTY focus events only for sessions with DECSET 1004 active, so [[crates/scribe-server/src/ipc_server.rs#handle_focus_changed]] also records each report in `has_focus`, and the reader replays that state when the mode turns on.

`has_focus` is one of the handles the registry entry and the reader share through [[crates/scribe-server/src/ipc_server/session_handles.rs#SessionHandles]].

An application that enables focus reporting *after* the client's last focus report — an AI CLI doing so during startup in the already-focused pane — would otherwise never learn it holds focus; Claude Code gates its own input-box cursor on focus-in, so it drew none until some unrelated focus change (the reason clicking into an already-focused Claude pane showed no cursor). After each chunk, [[crates/scribe-server/src/ipc_server.rs#deliver_focus_state_when_reporting_enables]] latches `FOCUS_IN_OUT` against the previous chunk's value via [[crates/scribe-server/src/ipc_server.rs#focus_mode_newly_enabled]] and, on the off→on edge, writes `\x1b[I` or `\x1b[O` — mirroring tmux, which reports the current state at enable time. It runs after the stale-mode reset so a 1004 that reset just cleared is not treated as newly enabled.

Before persisting and broadcasting `AiStateChanged`,  folds optional metadata (`context`, `model`, `tool`, `agent`, `conversation_id`) from the previously-stored live-session state into the incoming event when those fields are `None` and the provider matches. State-only hook OSC sequences (e.g. `ClaudeState=permission_prompt`) therefore preserve the live context-window fill set by the statusLine producer instead of clobbering it. An event that names a *different* conversation than the stored state inherits nothing, exactly as a provider switch does — see [[common#Common#AI State]].

Shell integration can also emit OSC 1337 `ScribeContext` metadata describing whether the current pane is remote, which host it is attached to, and the current tmux session name. The server stores that session context in the live session registry and rebroadcasts it on reconnect so the client can label panes before the next prompt redraw.

Terminal query callbacks share that same reader-task path. Clipboard loads, text-area-size reports, device-status replies, and dynamic colour queries are written back to the PTY from the live session state; colour queries fall back to the configured Scribe theme so foreground/background-sensitive TUIs see the real palette.

### Reader replies

Answers the reader owes its program wait in [[crates/scribe-server/src/ipc_server/pty_replies.rs#PtyReplies]], one FIFO per session, and are written from the read loop. The reader is never parked on a program that is not reading its input.

The reader used to await each of those writes: device attributes, colours, window size, Kitty graphics results, OSC 52 reads and the focus state. One write waits for as long as the program does not read, and a reader that is waiting is not draining output, so the program blocked on its own output and never got back to reading. A paste parked on the same PTY writer was enough to start it, and a close could not unwind it because the cancel was not observed there.

[[crates/scribe-server/src/ipc_server.rs#send_pty_reply]] queues the answer and waits for the queue to empty for at most [[crates/scribe-server/src/ipc_server.rs#PTY_REPLY_WAIT]] (2 s). A PTY that is being read takes the answer at once, so it is still out before the reader looks at anything else. Otherwise the reader goes back to reading with the write kept in the queue, and does not wait on that backlog again. Cancelling the session or a handoff pause ends the wait early, and a reader parked for a handoff writes nothing until it is resumed ([[server#Server#Handoff#Reader Pause]]). The write in progress is a future the queue holds, so turning away from it neither cuts an answer nor repeats one, and answers leave in the order they were queued: an image result still precedes the answer to a device-attributes query behind it. The empty OSC 52 answers for denied reads, once written by a detached task each, take the same queue.

The queue holds 256 answers and 1 MiB behind the one being written. A program that keeps asking without reading loses the newest answers, with one log line per backlog. An OSC 52 answer samples the input authority when it is queued and is sent empty if control changed before it is written. A lease that has run out by the clock but has not been expired yet has not changed the generation, and it still refuses ([[crates/scribe-server/src/session_control.rs#permits_legacy_unbroken_at]]): an answer queued while a phone held the session is not released by the lease lapsing. A remote desktop's answer is also sent empty once that connection is off the session ([[crates/scribe-server/src/ipc_server/pty_replies.rs#ClipboardReply#while_attached]]), since a share can end without a control change; a local window's answer is kept. Its text is decided with the PTY writer held, on every attempt to start the write, so it is decided again when a full PTY has room or when the write is taken back for a park and retried.

### Input lanes

Every connection queues keys, pastes and focus reports per session in [[crates/scribe-server/src/ipc_server/input_lanes.rs#Pending]] and reads on. A PTY whose program stopped reading holds only that session's lane.

The loop used to await each local write before it read the next frame. A paste larger than the PTY holds, into a pane running a build or `sleep`, parked the window's only connection: no input reached other panes, no `Resize` or `CloseSession` was served, and a client that quit left its window registered until the program read or died. Remote connections had lanes first; local ones now use the same ones.

Only the head of a session's lane runs, so a session's input stays in the order it was sent. The loop polls the lanes before it dispatches the next frame, so input the PTY takes at once is still written ahead of the frame behind it. Input that has to wait is overtaken: a `Resize` or a `CloseSession` for the stuck pane is served while its paste waits. Input for the stuck pane itself stays in order behind that paste. Every job races its session's exit gate, so closing a session discards what was queued for it.

A lane job runs only when its connection's task polls the lanes, and it waits on locks other code needs: the session's input barrier, PTY writer and `Term`, the workspace manager and the share registry. A tokio lock goes to the first waiter in line whether or not anyone polls it, so the task never awaits anything that can take one of those locks without polling the lanes in the same `select!`. That covers the frame read, the admission check ([[crates/scribe-server/src/ipc_server/input_lanes.rs#admit]], which borrows no lane for that reason), a frame's handler, and the handler the task still has to finish after the connection has ended. Without it a window whose output failed while a `Resize` waited on the `Term` behind a paste never ended: the handler waited on a job nobody ran, and the session's `Term` stayed locked.

What a full lane, a failed write and a disconnect do depends on the [[crates/scribe-server/src/ipc_server/input_lanes.rs#Sender]]. A local window is never disconnected for typing into a busy program. Each of its sessions admits 1024 jobs and 8 MiB of paste text, counting the one running. Input beyond that is discarded whole and the window receives one `Error`. The lane then takes nothing until it has emptied, so the program sees everything up to a single gap and never a command with its middle missing. Other sessions are unaffected. A failed write is logged and the lane moves on.

A local window's interrupt key clears its lane, when the terminal itself would flush its input for that key. [[crates/scribe-server/src/ipc_server/input_lanes.rs#input_effect]] reads the session's modes with one `tcgetattr` on the PTY master: signals on (`ISIG`), flush on signal (`NOFLSH` clear), and the key is exactly the interrupt, quit or suspend character the program has set. That is when the kernel throws away the input it holds, and the lane then does the same to the keys and pastes that have not reached the kernel yet, with the interrupt taking their place.

The modes are asked, never assumed. A raw-mode program gets Ctrl+C as ordinary data; printable bindings for signal and literal-next characters work too. Only a standalone signal key can clear the lane. The lane tracks quoting by byte: Alt+Ctrl+V ends in Ctrl+V, and the next byte is literal, even in a different key frame. Consecutive literal-next bytes quote each other. A later interrupt can discard a whole waiting quote chain, but if any member has started or must survive (an earlier interrupt or a focus report), its partners stay. Focus reporting and paste brackets are chosen at write time; if either possible encoding leaves a quote, the next signal key cannot speculatively discard typing. Unreadable modes, ambiguous bindings and unsupported input transformations likewise do not trigger a purge. A known interrupt ends a lane's refusal but still waits behind its running write. A quoted one discards nothing, but it is admitted even over the limits because it uses the quote up; refused, it would leave the quote standing and every later interrupt would be refused with it. So a lane holds at most one frame beyond its limit. Remote lanes do not inspect terminal modes or discard typing.

When a local connection ends, input it had already sent gets [[crates/scribe-server/src/ipc_server/input_lanes.rs#LOCAL_DRAIN_GRACE]] to reach its PTYs. That is immediate unless a program is not reading, so a script that types and hangs up is still heard. After the grace a paste that had started finishes on its own and input that had not started is discarded. A remote connection follows [[server#Remote Control#Remote input scheduling]] instead.

Every desktop key, paste and focus write runs one transaction, [[crates/scribe-server/src/ipc_server/pty_input.rs#write]], whether its frame waited in a lane or was dispatched directly. It takes the session's input barrier and then the PTY writer, asks the caller and the input authority again before the first byte, and holds the barrier to the last one. Cancelling the session's exit gate ends it at any point. Mobile and agent input take the same two locks in the same order and are otherwise not on it: a leased phone writes exactly when desktop input is refused, its admission consumes a sequence number once and refuses with typed reasons, and its two-second deadline abandons a write and releases the barrier where the transaction finishes a started write with the barrier held. The module documentation lists each difference.

#### Bracketed paste body

Between the paste brackets every control character except tab, LF and CR is written as a space, so pasted text cannot end its own paste and have the rest run as typed input.

[[crates/scribe-server/src/ipc_server/pty_input.rs#write]] picks the brackets and blanks the text in the same step, with [[common#Bracketed Paste Text]]. The result is never longer than the text the lane counted, and a bracketed paste still ends in `~`, which is what [[crates/scribe-server/src/ipc_server/input_lanes.rs#input_effect]] assumes. A paste without brackets is written unchanged.

### Detach and Reattach

Client disconnection clears the client writer, while PTY EOF removes that session from live and ownership state before reconnect or handoff.

`CloseWindow` removes the whole window and its persisted tree. `CloseSession` and `CloseWindow` tear down the session's [[crates/scribe-server/src/pty_guard.rs#PtyGuard|PtyGuard]] for fresh sessions, which sends SIGHUP off-worker, but handoff-restored sessions have `pty: None` so  sends `kill(child_pid, SIGHUP)` explicitly. Neither signal guarantees the reader ever sees EOF — the child may trap SIGHUP, and the master fd stays open in the reader and the resize fd regardless — so both close paths cancel the session's exit gate, join the reader under the two-second bound, and drive the same finalizer described under [[server#Server#Sessions#PTY Reader Task|PTY Reader Task]]. `CloseWindow` does all three after its `WindowClosed` reply so the pre-existing reply ordering is preserved.

`ipc_server.rs` remains the transport and message-dispatch layer for `AttachSessions`, but `attach_flow.rs` owns the reattach sequence itself: attach-entry preparation from live sessions, buffering sink install, pre-snapshot Term and PTY resize, `take_session_replay` for the zstd-compressed ANSI replay, and the buffered flush. Per-session metadata and per-workspace names travel on the preceding `SessionList` response, so the attach fan-out is just `SessionCreated` + `SessionReplay` per session.

A `CreateSession` is already an attach. [[crates/scribe-server/src/ipc_server.rs#register_session]] rechecks the creator and destination before publishing anything. Under the live-session, share and workspace guards, [[crates/scribe-server/src/ipc_server.rs#admit_created_session]] files the new session, installs its first sink, negotiates images and queues the announcement. A displaced creator receives neither metadata nor startup output, only an error naming its request ([[protocol#Server Messages#Session Events#Create answers name their request]]). An abandoned spawn drops its PTY before the reader starts and returns any recovered history to the launch ID for retry. A client that follows it with `AttachSessions` re-points a sink that is already correct, pays for a whole replay of a terminal that has emitted nothing, and drives the PTY through a second grid; the GPUI client and the `scribe-test` harness therefore both send only the `Subscribe`.

Each session's attach work runs on its own `tokio::spawn`ed task and the per-session futures are driven via `futures::future::join_all`, but the fan-out is bounded twice over because `AttachSessions` is reachable from LAN peers. The request is first collapsed to one entry per distinct session id, so a repeated id can neither pay for a second whole-grid snapshot nor re-open that sink's buffering window while the first attach is still building its replay. A process-wide semaphore then admits at most eight replay builds at a time, which holds transient allocation at a constant instead of letting one message make it a function of how many sessions that message names. The CPU-heavy steps (`snapshot_term`, `snapshot_to_ansi`, zstd) run on the blocking pool via `spawn_blocking` rather than on a runtime worker, so a batch of replay builds cannot stall every other session's I/O scheduled on those threads. The shared IPC writer is a `tokio::sync::Mutex`, which serializes only the final enqueue without blocking the parallel replay builds.

On an exclusive attach the server usually resizes each session's Term and PTY to the client-provided dimensions before taking the replay. This ensures the replay matches the client's pane grid and absorbs the shell's SIGWINCH response before the replay is taken. Handoff-restored sessions take the same path: restore has already fed the predecessor's replay into the `Term`, so nothing is parked for the first attach and `take_session_replay` reads only the `Term`, never the live-session registry. The retired v4 `HandoffSession.snapshot` field stays on the wire for shape compatibility but is never read; a session whose replay is absent or undecodable restores blank.

#### Attachment is read from the sink set

Whether a connection is attached to a session is one fact with one owner: [[crates/scribe-server/src/ipc_server/output.rs#AttachedSinks#is_attached]] on the session's own sink set.

A sink takes output from the moment it is installed, and its connection is attached once the attach or create that installed it has completed ([[crates/scribe-server/src/ipc_server/output.rs#AttachedSinks#admit]]), so input that arrives while an attach is still buffering is refused as it always was. A connection re-attaching a session it already holds stays attached while its sink is replaced. Every frame that addresses a session asks this first, except `CloseSession`, which needs only the window, through [[crates/scribe-server/src/ipc_server.rs#session_attached]], and input that waited in a lane asks the same sink set again when its turn comes.

Removing a sink ends the attachment in the same step: a takeover, a disconnect, a mode change that detaches a remote, and a workspace move need no second write, and a displaced connection fails the attach check itself. A takeover takes the displaced connections' sinks out of every session as their own disconnect would ([[crates/scribe-server/src/ipc_server.rs#release_displaced]]), so a session the new controller never attaches does not go on streaming to the connection that lost the window. A session's exit and a re-home revoke every attachment and leave the sinks, since a sink may still be owed `SessionExited` ([[crates/scribe-server/src/ipc_server/output.rs#AttachedSinks#revoke_all]]); both close paths revoke all attachments before cancelling any reader. A disconnect and a clipboard answer find the connection's sessions by asking every live session.

The window-control and session-ownership checks behind the attach check stay, and neither is redundant with it. A takeover re-binds the window under the share lock and takes the displaced sinks out a step later, `CloseWindow` and `CreateSession` name no session to check, and the attachment is a record each path that moves a session has to keep in step, while [[crates/scribe-server/src/ipc_server.rs#session_owned_by_window]] asks the workspace manager every time.

#### An attach is authorized again when its sink goes in

An attach waits before it installs its sink, and its connection can lose the session meanwhile. [[crates/scribe-server/src/ipc_server.rs#AttachAuthority#begin_sink_attach]] asks again and installs nothing for a connection that may no longer attach.

`AttachSessions` is authorized when it arrives, and each session's task then waits for that session's replay order, for one of eight replay build slots, and for the build. A guest could keep attaches queued, be removed from its share by a switch back to single control or by the owner leaving, and have a queued task put its sink straight back and admit it; after a workspace or tab move the same task attached it to a session in a window it has no part in. The gate holds the share registry and then the workspace manager read-locked across the check and the install, and asks what was asked at the start: the connection still belongs to its window's share, and no other window owns the session.

Everything that ends that right changes it under the write side of one of those two locks, and what takes the connection's sinks out does so afterwards. A mode change removes the remotes from the share and then detaches them; the owner leaving, and any disconnect, releases the share before [[crates/scribe-server/src/ipc_server.rs#detach_sessions]] runs; a re-home changes ownership and severs the session's sinks under the workspace manager's write guard. So an install either comes first and is removed with the rest, or sees the change and does not happen. A takeover re-binds the share and then detaches what it displaced the same way. The removal asks every live session rather than the window's, since a session can leave the window between the two steps.

[[crates/scribe-server/src/ipc_server.rs#admit_attached_sessions]] asks once more as the batch is admitted, holding live sessions, window shares and workspace manager read-locked in that order, the order [[crates/scribe-server/src/ipc_server.rs#commit_workspace_move]] takes their write sides. A sink that went in while the connection still had the session is removed there instead of admitted. The sink installation reads the sharing mode again after the replay waits. A host attach queued before sharing was enabled must keep every new viewer and report its size as a viewport instead of resizing the grid directly.

The gate's locks are released once the sink is in, and the attach still has a resize, an announcement and a replay build ahead of it. A sever that lands in that stretch takes the sink out, so each later step first asks whether its sink is still on the session ([[crates/scribe-server/src/attach_flow.rs#still_installed]]) and the attach stops when it is not: [[crates/scribe-server/src/ipc_server.rs#resize_term_while]] asks with the `Term` held and leaves the grid and the PTY as they were, and neither `SessionCreated` nor `SessionReplay` is sent.

#### An attach moves the input generation only to end control

An exclusive attach revokes a session's input authority only when there is control to end. Showing a tab or focusing a pane leaves the generation alone, so keys typed before the attach is answered are still written.

[[crates/scribe-server/src/ipc_server.rs#AttachAuthority#begin_sink_attach]] decides it under the locks that install the sink. It revokes when a phone has a claim on record, when the attach took another connection's sink out, which [[crates/scribe-server/src/ipc_server/output.rs#AttachedSinks#begin_attach]] answers as it does so, or when no window owned the session and the attach is adopting it. A claim is a lease or a petition ([[crates/scribe-server/src/session_control.rs#InputAuthority#has_claim_on_record]]), and a lease that has run out counts until its connection expires it, because its generation still stands. The adoption case covers a phone's claim that was allowed because the session had no desktop sink; clients are told no generation for a session outside their window, so nobody's typing is lost. A shared join never revokes.

The attach after a reconnect's `Hello` revokes nothing either, because the `Hello` already did: an exclusive one runs [[crates/scribe-server/src/ipc_server/mobile_control.rs#desktop_attached]], which moves the generation of every session of the window. That is the only fence for a new connection, for a phone's claim checked before it arrived as much as for its predecessor's input.

The size a phone gave the session ends with its control, so the same step takes the desktop size it had replaced. [[crates/scribe-server/src/attach_flow.rs#resize_for_attach]] drops it when the attach names a grid of its own and applies it before the snapshot otherwise, as for a pane repair, or when the connection loses the session before its size goes in. Left on record, the phone's later release would put that old size over the attach's. The program is also told the desktop's focus again ([[crates/scribe-server/src/ipc_server/mobile_control.rs#refresh_focus_soon]]), on a task of its own so that a program that is not reading does not delay the replay.

The generation used to move on every exclusive attach. The client learns the new one only after the replay, so on a slow link the start of a command typed after a tab switch was dropped without a word.

Input that names another generation is dropped and logged at debug level, and its sender alone is sent the current `SessionControls` ([[crates/scribe-server/src/ipc_server.rs#input_generation_current]]), so a client fenced by a real control change learns the new generation from its first dropped key. Inventory construction and delivery run in order. After construction, [[crates/scribe-server/src/ipc_server/session_access.rs#publish_inventory]] checks membership and support under the share guard through enqueue. A previous generation is never accepted.

#### Lossless Attach

Attach installs the sink BEFORE the replay snapshot and reconciles the two with a per-session commit cursor, so no output falls into the window between them.

Attach used to snapshot the Term first and install the sink afterwards. Every byte the PTY emitted in between went to a sink-less no-op send and was lost — a real gap on any session with live output. Installing first instead is not a fix on its own: the new sink would receive live chunks the later snapshot also carries, and the client would render them twice.

The reconciler is `TermCommit`, a monotonic per-session cursor read and written ONLY inside the session's `Term` critical section. A PTY chunk advances it by its byte count in the same `feed_term` call that feeds the Term; a Term mutation that carries no bytes but has a client-side frame of its own — the AI-scrollback trim in `trim_term_scrollback` — ticks it by one. So "the cursor reads C" and "the Term reflects everything tagged at or below C" are the same statement, with no second critical section to keep in sync. A resize or a new scrollback limit must not move the cursor, because the reader stamps a chunk's frames from it before taking the lock. Those move only the type's second counter, the revision, which every mutation moves and which [[server#Server#Crash Recovery Dump#Dirty tracking and cadence]] relies on.

The sequence per session is: take a replay-build slot; install the sink in the **Buffering** state (`begin_sink_attach`); emit `SessionCreated`; take the snapshot and the cursor value `O_snap` together under one `Term` lock (`take_session_replay`); build and send the replay off-lock; then flush (`finish_sink_attach`) — buffered frames tagged above `O_snap` go out in emission order, frames at or below it are dropped because the replay already carries them, and the sink flips to **Live**.

The slot is taken before the sink goes in rather than around the build alone. A sink that started buffering and then queued behind the cap would keep accumulating frames it must eventually shed, and a shed backlog costs a full resync replay — the cap would feed the work it exists to bound. Waiting first is free instead, because the snapshot taken after the wait already contains everything emitted during it. The one exception is `SessionExited`, which no snapshot reproduces. After waiting for the slot and both authority guards, [[crates/scribe-server/src/ipc_server.rs#AttachAuthority#begin_sink_attach]] checks the exit gate and installs the sink under the same lock the finalizer uses to claim exit. If exit wins, the attach sends nothing. If installation wins, the sink buffers the exit behind the replay. Admission and orphan adoption also check the gate under the sink lock, so neither can revive an exited session.

Buffering holds every sink-bound frame, not just `PtyOutput`: `process_pty_chunk` also emits `TrimScrollback` on the same path, and replaying a scrollback trim against a snapshot that already reflects it would corrupt the client's history. Frames no snapshot can carry (metadata, `SessionExited`, workspace naming) are tagged with no cursor value at all and always flush. A buffer that outgrows its budget sheds replaceable output and requests a replay. It keeps exit and metadata frames in order. If those controls alone exceed the connection limit, the queue closes.

Attach, subscribe, and snapshot requests are scoped to the caller's attached sessions and window ownership. A session belongs to the window the workspace manager maps it to and only that window's connections attach it ([[crates/scribe-server/src/ipc_server.rs#window_may_attach]]). A session mapped to no window is an orphan a handoff could not place. [[crates/scribe-server/src/ipc_server.rs#listed_session_ids]] skips sessions whose exit is claimed and initially offers orphans to empty local windows. Once a local window adopts one, [[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#note_orphan_adoption]] remembers that window for listing the remaining orphans, even on reconnect. This ends when none remain or the window loses its last session. Listing gives the siblings no owner: a remote peer can neither list nor attach them. They are tabs of that window all the same, so its local client can close one ([[crates/scribe-server/src/ipc_server.rs#window_may_close]]), and [[crates/scribe-server/src/ipc_server.rs#finalize_session_exit]] tells the local clients they were listed to ([[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#recovers_orphans]]) when one ends. Closing the window itself leaves them running for the next one. `a_tab_no_window_owns_closes_and_ends_for_the_window_it_is_listed_to` covers both, and that a peer can neither close one nor hear of it. The frames that name a session without attaching to it (a tab mirror, `MoveSession`, `Subscribe`, a snapshot request) ask the same question through [[crates/scribe-server/src/ipc_server.rs#session_owned_by_window]], so a peer can neither mirror an orphan nor re-file it into a workspace whose window the next restore would hand it to. A local attach of an orphan makes it a session of the attaching connection's window ([[crates/scribe-server/src/ipc_server.rs#AttachAuthority#adopt_orphans]]); left unmapped it stayed attachable from every local window, and its adopter's reported tree, which may only name the window's own sessions, was refused and so not kept. A `CloseSession` that is refused, because its sender lost the window, changes nothing; it used to unmap the session and so make one such orphan. A new connection may claim a persisted window ID only when that window is not already connected;  resolves and registers that decision under one write lock so concurrent claims cannot race into a duplicate. On disconnect,  removes the window's connected-client entry only when the stored writer is still this connection's (`Arc::ptr_eq` identity), so a stale disconnect from a client already superseded by a newer client for the same window cannot evict the new owner and make the window look unconnected.

When the connected-client map drops to zero, the server starts a short 250 ms grace timer before asking the singleton settings process to quit over `settings.sock`. If a client reconnects during that grace window, the settings shutdown is skipped so hot-reload or restart handoffs do not spuriously close the settings window.

### Terminal Resize

Resize updates the alacritty_terminal grid and sends `TIOCSWINSZ` via ioctl to notify the foreground process group.

That apply is paced per session to at most four per second. A drag republishes a pane's grid every frame, and every report used to drive its own full `Term` reflow plus a `TIOCSWINSZ`, so the reflows ran at event rate and the child paid one `SIGWINCH` per step for a single gesture. [[crates/scribe-server/src/ipc_server.rs#ResizePacer|ResizePacer]] admits the first report immediately — an isolated resize is never delayed — then holds the newest report as pending and arms one trailing apply for the remainder of the 250 ms interval; reports landing while it counts down replace the pending size instead of arming a timer of their own. The drag therefore costs a leading apply, one per interval it spans, and a trailing one at the size it stopped on. Cell pixel dimensions are still recorded from every report, since they cost no reflow: server-driven applies and the next handoff read them. The reader answers a text-area size query (`CSI 14 t`) from the grid observer's cell size instead ([[crates/scribe-server/src/ipc_server.rs#current_window_size]]), which only an applied resize sets, in the step that sets the PTY's winsize, so the answer agrees with the pixel size `TIOCGWINSZ` reports. An attach whose size names cells but no grid applies neither. A handoff hands over that applied cell size, not the last reported one ([[crates/scribe-server/src/ipc_server.rs#LiveSession#stage_for_handoff]]), so the successor, which seeds its observer from what it is handed and inherits the PTY with its winsize, answers the same. A session that leaves the registry mid-drag cancels its armed apply by construction: the trailing task finds nothing to resize.

An armed timer holds a size, and a size only stays applicable while the drag that reported it is still the last word on the grid. Registry presence alone is not that guarantee: a drag can end in a disconnect, and the session survives it. Detach therefore drops the held size once the last sink leaves ([[crates/scribe-server/src/ipc_server.rs#ResizePacer#discard_pending|discard_pending]]), and the two applies that bypass the pacer entirely — the attach-time resize in [[crates/scribe-server/src/attach_flow.rs#send_attach_replay|send_attach_replay]] and the shared-window authoritative grid — report themselves to it afterwards through [[crates/scribe-server/src/ipc_server.rs#note_unpaced_resize_apply|note_unpaced_resize_apply]] ([[crates/scribe-server/src/ipc_server.rs#ResizePacer#note_external_apply|note_external_apply]]). Without that, a client that dragged and disconnected mid-interval left a timer that matured up to 250 ms later over the geometry the *next* client had just attached at, reverting a fresh pane to the departed client's size. Both clears leave `armed` set, so the in-flight task still owns the disarm and a report admitted before it fires cannot start a second, overlapping timer. Recording the direct apply also folds it into the pacing window, so the first report after an attach is spaced like any other instead of buying an immediate extra reflow. A detach that leaves other sinks attached keeps the pending size, since the drag it belongs to is still someone's.

A deferred apply owes the client a repaint. An exclusive client's `RequestSnapshot` may have returned before the reflow, and a shared client waits for the push instead of asking on each zoom step (see [[client#Input#Resize Coordination]]). [[crates/scribe-server/src/ipc_server.rs#broadcast_post_resize_snapshot|broadcast_post_resize_snapshot]] closes that window: once the trailing apply — or the shared-window authoritative-grid apply — has reflowed the `Term`, a fresh compressed `SessionReplay` is fanned out to every sink attached to the session. `RequestSnapshot` uses that same bounded whole-pane replacement instead of the legacy per-cell `ScreenSnapshot`, whose 10,000-row form can exceed the 64 MiB message limit before a byte reaches the socket. Pacing itself is untouched; the push rides the apply that pacing already scheduled.

Two cases deliberately push nothing. A leading apply completes before the `RequestSnapshot` its own report carries is dispatched, so that reply already describes the applied grid and a push would only duplicate it. An apply that moved no grid is likewise redundant, which is why [[crates/scribe-server/src/ipc_server.rs#resize_term|resize_term]] reports whether the dimensions actually changed and the deferred callers push only when they did. [[crates/scribe-server/src/ipc_server.rs#repair_session]] serializes requested and pushed repairs with attach per session. It buffers the recipients' output before capture, publishes the replacement, then releases frames newer than its [[crates/scribe-server/src/ipc_server.rs#TermCommit]] cursor. A key echo during compression cannot arrive before the reset that would erase it. Failure or cancellation releases the backlog without advancing the cursor.

### Find Snapshot Reuse

[[crates/scribe-server/src/ipc_server.rs#handle_search_request]] answers each query edit from a full [[crates/scribe-common/src/screen.rs#ScreenSnapshot]] of the session grid. That snapshot is taken once per query burst and reused, not once per keystroke (spec 017 US8-2).

The snapshot is the expensive half: 27.6 MiB at 120x36 and 46.0 MiB at 200x50 with the default 10,000-line scrollback, in three allocations, taken under the same `Term` mutex the PTY reader needs for every chunk it feeds. [[crates/scribe-server/src/search_cache.rs#SearchSnapshotCache]] holds it against a [[crates/scribe-server/src/search_cache.rs#SnapshotKey]] of the session's [[crates/scribe-server/src/ipc_server.rs#TermCommit]] cursor plus the grid shape, both read under that same guard. A later edit that finds the key unchanged reuses the picture and holds the lock only for the comparison; a mismatch discards the entry and re-snapshots. The cursor covers new output and the shape covers a resize, which mutates the coordinate space matches are reported in without advancing the cursor.

Two things drop the entry outright. [[crates/scribe-server/src/ipc_server.rs#feed_term]] invalidates it inside the critical section it already holds, so the bytes that made the picture stale also release its allocation instead of leaving tens of megabytes resident until the next query; an atomic `populated` flag keeps that to one relaxed load per chunk when no overlay is open. The client's `SearchClosed` does the same when the find overlay closes. Both are advisory in the same direction — the cache never serves a stale picture, because the key check is what decides, not the release.

Reuse and the client's 150 ms debounce cover disjoint cases. Against an idle session the debounce still leaves one request per typing pause and reuse makes every later request cost a key comparison: a 10-character query holds the `Term` for 38.5 ms instead of 339.4 ms at 120x36. Against a session producing output the cache is always cold — every feed drops it — and the debounce is the whole fix, cutting the reader's wait 11.5x over a fixed window.

### CWD Change Suppression

Shells emit OSC 7 from their prompt hook, so the same directory is reported on every command. The server tracks the last CWD it pushed through the metadata pipeline per session and drops a repeat before any further work.

Suppression runs ahead of the registry write, the `CwdChanged` and `GitBranch` frames, the `.git/HEAD` walk and the workspace-manager write lock, so an unchanged directory costs one registry compare per prompt instead of two client frames and a filesystem walk. A report that survives the check is the invalidation signal for anything caching per-CWD state. Suppression starts over at handoff, so the first report after a hot reload still reaches clients that only saw the previous process. The `/proc` fallback and the hook channel feed the same pipeline and are deduplicated by the same check.

[[crates/scribe-server/src/ipc_server.rs#publish_cwd_report]] sends the directory to attached sinks and to other participants in the session's owning window, so an inactive tab's project stays current before attach. The server enables this metadata queue only after queuing `Welcome`, or at registration for a legacy connection without `Hello`. It sends `CwdChanged` and any resulting `WorkspaceNamed` without adding a terminal sink. Participants already attached receive the frames through their existing sink, including its replay buffer.

The server records the report and enqueues the frames while holding the live-session, share, workspace and attached-sink guards in that order. This keeps the session directory, selected project and recipients consistent during a move. CI refresh runs after those guards are released.

### Retained Prompt History

The server keeps each session's prompt-bar history next to its AI state, so a client that attaches after the prompts were submitted gets the bar from `SessionList` instead of waiting for the provider's next hook event.

`MetadataEvent::PromptReceived` used to be forwarded and forgotten: the only copy of a session's prompt history lived in the client that happened to be attached when the prompt was typed, and a client restart against a surviving server therefore lost every prompt bar with no path back — an idle conversation emits no further hook events, so "wait for the next one" can mean forever. [[crates/scribe-common/src/protocol.rs#SessionPromptState#record_prompt|SessionPromptState::record_prompt]] now folds each prompt onto the live session's [[crates/scribe-common/src/protocol.rs#SessionPromptState|SessionPromptState]] from the same [[crates/scribe-server/src/ipc_server.rs#persist_session_metadata|persist_session_metadata]] funnel that already retains title, CWD, context, and AI state, and [[crates/scribe-server/src/ipc_server.rs#handle_list_sessions|handle_list_sessions]] ships it on `SessionInfo.prompt_state`.

The fold *is* the client's — `AiChrome::record_prompt` calls the same method on the same shared record, so the first prompt is latched once, the latest is replaced, the timer restarts, and a bar painted from a session list is the same bar the live path would have built. `AiStateCleared` clears the history, live state, and provider hint, matching the client's own `forget` boundary: the provider exiting ends the conversation the history belongs to, and keeping any of those fields would repaint dead AI chrome or re-enable provider-specific behavior for the next client to attach. Conversation *switches* clear history on the same boundary: [[crates/scribe-server/src/ipc_server.rs#persist_session_metadata|persist_session_metadata]] compares the incoming `AiStateChanged` against the stored state with [[crates/scribe-common/src/ai_state.rs#AiProcessState#switched_conversation_from|switched_conversation_from]] before overwriting it, and drops `prompt_state` when the two name different conversations. The client retires its own copy on the same edge, so without the server half a hot restart — or a snapshot written after the switch — would repaint the retired conversation's rows and resume its count from where the dead conversation left off.

Instants travel as Unix-epoch seconds rather than `SystemTime`, matching how the restore snapshot already persists them — [[crates/scribe-common/src/protocol.rs#epoch_secs|epoch_secs]] is the single encoder both sides call. The elapsed timer's freeze is shared the same way: [[crates/scribe-common/src/protocol.rs#SessionPromptState#note_prompt_progress|SessionPromptState::note_prompt_progress]] stamps `latest_prompt_finished_at` on the first state edge that leaves `Processing` and clears it on the way back in, so a reattaching client reads back the frozen figure instead of a timer that starts running again from the original prompt instant.

#### Retained prompt history

Two prompts folded onto an empty record latch the first, track the latest, and count both; the AI state edges that follow freeze the elapsed timer once and release it when work resumes.

#### SessionEnd clears reattach chrome

After attention dismissal leaves only a provider hint, prompt history, or task label, `AiStateCleared` removes all three so a later session list cannot restore AI chrome for the exited provider.

### Git Branch Detection

On a CWD change that survives suppression, the server walks up from the working directory (depth limit 50) looking for `.git/HEAD`. It extracts the branch name from `ref: refs/heads/...` or returns the first 8 characters of a detached HEAD commit.

The walk is blocking filesystem I/O, so async callers reach it through [[crates/scribe-server/src/ipc_server.rs#detect_git_branch_bounded]]: it runs on the blocking pool under a 2 s deadline. A directory on a mount that no longer answers (a hard NFS mount, an sshfs without keepalives) therefore costs a lookup the deadline once, never a Tokio worker, and the caller caches the "no branch" answer like any other. The walk itself cannot be cancelled, so [[crates/scribe-server/src/ipc_server.rs#ParkedGitWalks]] remembers it by directory: while it is still parked, every lookup of that directory answers "no branch" at once without starting another thread, and the entry is dropped when the walk returns so a recovered mount is walked again.

The walk is memoized per session by the directory it was taken in — a `(session, cwd)` key, since the [[crates/scribe-server/src/ipc_server.rs#GitBranchCache|cache]] hangs off the live session. A CWD report that survives suppression names a different directory and therefore misses, which makes the report itself the invalidation signal; a 5 s TTL bounds how stale a cached answer can be for a session that never moves, since a `git checkout` from another terminal produces no report at all. "Not in a repository" is cached like any other answer. The metadata pipeline never holds the registry guard across the walk: it looks the entry up, releases the guard, walks, then stores. `ListSessions` shares the same cache, so a client polling the session list costs one walk per TTL window instead of one per read.

Detection is skipped outright when the session's attached-sink set is empty. A detached session has nobody to render a branch, and the `SessionList` reply that precedes the next attach resolves it, so the walk would be pure waste.

#### Branch Resolution in ListSessions

A `SessionList` build splits branch resolution around its guards: the cache probe runs inline, and every miss is [[crates/scribe-server/src/ipc_server.rs#resolve_pending_git_branches|resolved]] once the live-session and workspace-manager read guards are released.

The distinct directories are walked together, so the reply waits at most one walk deadline however many of them have stopped answering.

Probing the memo is a path compare and a clone, so it stays under the guards; a miss is filesystem I/O and would otherwise block every registry and workspace writer for the length of the walk — the reply is built while holding both read guards, and the walk count scales with the number of panes in the window.

Misses are keyed on the directory rather than the session for the second half of the same problem. Panes are independent sessions with independent memos, so a split window sitting in one repository misses once per pane; keying the walk on the directory collapses those into one `.git/HEAD` walk that every pane in that directory shares. Each pending session is then handed the answer and stores it in its own memo, so per-session invalidation semantics are unchanged.

After a miss, [[crates/scribe-server/src/ipc_server.rs#handle_list_sessions]] reacquires the live-session, share and workspace guards in order. It checks the recipient again and rebuilds membership, CWDs, the tree and active projects from that snapshot. Holding the guards through enqueue keeps the list from going to a displaced connection or overtaking a live update.

### Git Push Detection

The server detects local pushes from Git's ref state and never treats PTY text as evidence of network activity.

[[crates/scribe-server/src/git_ref_watcher.rs#GitRefWatcherControl|GitRefWatcherControl]] is owned by `IpcServerState`. Fresh and handoff-restored sessions submit their initial CWD, and later `CwdChanged` metadata uses the same path. Registration runs on the blocking pool, never a PTY reader's Tokio worker. The gate a PTY reader checks first is the lock-free `github_ci_enabled()` setting, not the control's mutex.

The control's `running` mutex is held only for a field read or a swap. Registration and pruning release the mutex before running Git or waiting for the repository map. A stop tears the old watcher down outside the mutex, so `is_running` and the receiver hand-off, which async code calls on Tokio workers, never wait behind a `git` subprocess. The repository map is held for bookkeeping only, never across Git.

A registration discovers the repository, then enters it with its watches installed and its baseline outstanding ([[crates/scribe-server/src/git_ref_watcher.rs#GitRefWatcher#register]]), releases the map, takes the baseline, and installs it ([[crates/scribe-server/src/git_ref_watcher.rs#GitRefWatcher#install_baseline]]). The worker's [[crates/scribe-server/src/git_ref_watcher.rs#rescan]] plans under the map, snapshots with it released, and applies under it again. Watches still go in before the baseline, so there is no blind spot: a ref change that arrives while the baseline is outstanding finds the repository, is put back on the 250 ms debounce with its paths kept, and is compared once the baseline is in. A registration number keeps a snapshot from being installed into a later registration of the same repository, which it may predate.

A baseline that cannot be taken does not release the repository. Other sessions in it may have registered while Git ran and been told it is watched, which is what several restored tabs in one repository do; releasing it left them unwatched until one changed directory. The entry is handed to the worker, which takes the baseline itself after 1 s, then 5 s, then 30 s, and releases the repository only if all of those fail ([[crates/scribe-server/src/git_ref_watcher.rs#baseline_retry_delay]]). A baseline the worker takes is compared with itself, so the refs touched since the watches went in are reported, as for a change made while a registration was taking it.

Every `git` call has a 10 s deadline ([[crates/scribe-server/src/git_ref_watcher.rs#output_within]]). Git runs in its own process group with both pipes read on their own threads; at the deadline the group is killed and the caller gets `GitTimedOut`, so a checkout on a stalled network or FUSE mount costs a failed registration or rescan instead of a thread that never returns.

The kill itself is not always immediate: a process blocked in a filesystem request the kernel cannot interrupt (a FUSE daemon that took the request and stopped answering, which is sshfs after the network drops) stays alive until the request is answered. [[crates/scribe-server/src/git_ref_watcher.rs#end_overdue]] therefore waits half a second for the killed command and then hands it to a reaper thread, so the caller still gets `GitTimedOut` on time. Stopping the watcher likewise waits two seconds for its worker ([[crates/scribe-server/src/git_ref_watcher.rs#join_within]]) and then lets it go: the map is already empty, so the worker's remaining Git calls come to nothing and it ends at its next look for work. Without both bounds a config reload that switched the watcher off never returned, and the connection that sent it stopped dispatching.

[[crates/scribe-server/src/ipc_server.rs#handle_config_reloaded]] switches the watcher after it has released the live-session registry, on the blocking pool ([[crates/scribe-server/src/ipc_server.rs#switch_git_ref_watching]]): switching off joins the worker, and that wait used to sit under the registry's read guard, where it held up every session being created or closed.

Git resolves the worktree root, private git dir, and shared common dir, so a linked worktree's `.git` file is followed instead of parsed as a directory. Repositories sharing a common dir share a snapshot and watcher. Each live checkout keeps its own root and private Git directory. Snapshot reads can use any surviving checkout. The CI view sweeper prunes roots that no session uses on the blocking pool, without running Git. [[crates/scribe-server/src/git_ref_watcher.rs#GitRefWatcherControl#retain_cwds]] takes a registration cutoff before reading the session CWDs. A new session enters the live registry before submitting its CWD. Registering a checkout, even one already watched, stamps that root: the sweep keeps roots registered since the cutoff because the CWD list may predate them. It releases the session registry before resolving the paths and holds no repository map during resolution, so a stalled mount does not park registrations or rescans. The sweep holds only a weak reference to that watcher across the session snapshot and path resolution. Overlapping sweeps of the same watcher are skipped. Disabling can therefore release the watcher immediately. Its replacement can prune while the old sweep is still stalled, and is untouched when that sweep resumes.

Each repository watches its git dirs and common dir non-recursively, `refs` recursively, and `reftable` non-recursively. Native `notify` events debounce for 250 ms. Access events, including Git's own reads during a scan, do not schedule scans. A watch error or rescan request replaces that repository's native watcher with a 2 s `PollWatcher`; the fallback reads only local ref paths.

After a burst, Git plumbing reads local branch and tag tips plus every configured remote's tracking namespace. Tag tips are peeled to their tagged commit, so annotated and lightweight tags at the same head read the same OID. A changed remote-tracking OID qualifies only when it equals a local branch tip.

The debounce retains exact paths from mutating notify events. A loose tracking ref qualifies only its own mapped destination, including wildcard suffixes and exclusions. A loose tag at a local branch tip must match a unique tracking remote. A remote with several distinct push URLs is ambiguous. The mapped branch's checkout wins, then a unique observed checkout at that tip; an unchecked-out branch can use the sole registered root. Ref state is evidence, not a receipt: a local tag creation can still trigger discovery without a push.

Access events cannot qualify a generation. A burst that touches `packed-refs` or `reftable` also cannot infer one, so storage rewrites emit nothing. Tags at untracked OIDs infer no destination. A qualifying event emits [[crates/scribe-server/src/git_ref_watcher.rs#PushDetected|PushDetected]] with the canonical repository root, head SHA, remote name, and push URL.

[[crates/scribe-server/src/git_ref_watcher.rs#GitRefWatcher#start|GitRefWatcher::start]] returns `None` before allocating channels, a worker thread, or filesystem watchers when the feature is disabled. Live disable drops and joins the worker. On enable, [[crates/scribe-server/src/ipc_server.rs#apply_reloaded_config]] starts the watcher before reading the live session CWDs. Reports made during startup are included in that read, and later changes reach the running watcher directly. Enabled operation still makes no network request; the event only gates later CI polling.

### GitHub Actions Tracking

Local ref changes gate GitHub Actions discovery. Open panels can also request jobs for heads still shown after discovery stops.

[[crates/scribe-server/src/github_ci.rs#spawn_tracker]] owns one [[crates/scribe-server/src/github_ci.rs#GithubCiTracker|tracker]] per process. It consumes the watcher receiver, drops active polling on live disable, and uses [[crates/scribe-server/src/git_ref_watcher.rs#GitRefWatcherControl#subscribe_changes]] to reacquire a fresh receiver after re-enable. Startup, enable, and idle paths invoke neither `gh` nor HTTP.

Push-target HTTPS, SSH, and scp URLs must resolve to `github.com/{owner}/{repo}`. The pushed remote wins over any fetch remote, so fork pushes track the repository that received the push. Other hosts and malformed coordinates open no window.

One window covers one `(github.com, owner/repo)` head. Roots pushing the same head share that head's window, but a second head opens its own window beside the first instead of replacing it, so branches and worktrees running at once each keep their own bar and their own roots. [[crates/scribe-common/src/protocol/ci.rs#MAX_CI_TRACKED_HEADS]] bounds every side of the feature — poll windows, dismissal memory, and the client's stacked bands — so they cannot drift apart. A push past it retires the head opened first, dropping the detail demand for that head at those roots and publishing `Cleared`.

[[crates/scribe-server/src/github_ci.rs#HttpGithubApi]] validates the fixed production host or an explicit loopback-only `SCRIBE_GITHUB_API_URL` before invoking `gh auth token --hostname github.com`. The token stays inside the server and only enters an Authorization header for that validated URL. The CLI has 90 seconds to finish, including any credential refresh. A superseding push does not interrupt token rotation. The tracker discards idle credentials and refreshes after five minutes of active use.

The run-list request uses `head_sha` and `per_page=100`, retains an ETag for the exact URL, and handles `304` without replacing state. It applies no event filter, so every workflow run GitHub attaches to the pushed commit — `push`, `pull_request`, and any dispatched or scheduled run sharing that head — reaches the bar. The server-wide scheduler permits one attempt every 5 seconds and at most 720 attempts per rolling hour. A no-run window expires after 120 seconds, before a 25th request. Transient failures back off through 5, 10, 20, then 30 seconds. Successful revalidation, including `304`, resets backoff and clears the stale indicator. Only rate-limit responses delay other repositories: a reset header without exhausted quota is not a limit.

Up to 100 returned workflow runs contribute to the worst-status rollup. Queued or running remains non-terminal until every workflow completes; terminal precedence is failure, cancelled, then success. Workflow durations use GitHub's `run_started_at` and final `updated_at` when present. The server keeps a separate observation clock for display expiry. Missing or null branch, name and status have fallbacks; an invalid payload is diagnosed separately from a network outage.

Each poll response is normalized to the newest run per workflow at the tracked head before rollup, publication, detail selection, and the terminal-stop decision: [[crates/scribe-server/src/github_ci.rs#newest_per_workflow|newest_per_workflow]] keeps only the highest-id run for each `(workflow_id, event)` pair, so a retag's superseded run cannot poison the rollup while distinct workflows — and one workflow file triggered by two different events — all survive together.

A terminal rollup settles its window instead of dropping it: the head stops scheduling requests and leaves hot handoff, but stays tracked so the head cap can retire it and a later generation can reopen it. [[crates/scribe-server/src/github_ci.rs#GithubCiTracker#expire_discovery]] evicts the polling window on the first sweep at least two minutes after settlement. This clock is independent of the discovery deadline and the visible head's expiry. Sweeps run on tracker activity, so an idle tracker does not wake just to evict a settled window.

A trusted same-OID generation at a window's unchanged head reopens it in place, settled or not — observed state and roots carry forward and polling timers restart, but nothing is cleared or published as `Cleared`. If the polling window expired, the tracker recovers the baseline from the same repository's visible head. The reopened window records the highest run id it had already published; while GitHub keeps returning only that previous generation, the response publishes but cannot settle the window, so a slow new run is not missed. If discovery times out, a still-active workflow keeps polling. An unchanged terminal run keeps its previous timestamps, so waiting for a generation cannot drift the elapsed clock. Ordinary same-head events merge repository roots without resetting polling, and a changed head only opens its own window, so neither duplicate watcher delivery nor a push on another branch can discard live state.

Authentication or permission failure before observation logs once and hides the window without HTTP after failed `gh` auth. Offline failures retry with bounded backoff. Failures after observation publish the last state as stale; terminal state stops polling. Tracker updates route through [[crates/scribe-server/src/ipc_server.rs#publish_ci_run_delta]], which retains capability, repository, and dismissal gates.

Job detail reuses that tracker, token, HTTP implementation, and server-wide
scheduler. [[crates/scribe-server/src/github_ci.rs#GithubCiTracker#set_detail_interest]]
creates demand from the shown head, including a finished head whose polling window has expired. The last close or disconnect drops demand. Joining viewers receive cached jobs immediately. Changes to the workflow list invalidate superseded jobs and ETags. Each completed run gets a final jobs fetch, then stops scheduling once all jobs finish. The loop alternates ready
run and detail work on the shared cadence; [[crates/scribe-server/src/github_ci.rs#HttpGithubApi#prepare_jobs]]
requests the trusted per-run jobs endpoint only while demand exists. Each
response keeps at most 100 jobs, each job keeps at most 100 steps, and provider
strings stop at a valid UTF-8 boundary no later than 256 bytes.

[[crates/scribe-server/src/ipc_server.rs#set_ci_detail_interest]] accepts capable
owning and read-only viewers for roots visible in their window. Only
repository/head/open state crosses IPC; `gh` authentication and its token stay
inside the server. Detail snapshots return directly to interested writers and
are not stored in hot-handoff state. The server checks membership, capability and project root again before polling. [[crates/scribe-server/src/ipc_server/ci_replay.rs#deliver_ci_details]] holds those checks through enqueue so a transfer cannot interleave. A permanent error tells the panel that detail is unavailable; reopening retries.

[[crates/scribe-server/src/handoff.rs#HandoffState]] carries active descriptors, roots, remaining discovery time, same-head generation baseline, dismissed roots, and last bounded state without credentials. The successor re-polls each descriptor once, then resumes normal cadence; older named-map handoffs default to no active CI windows.

#### Shown heads

The server owns what every viewer of a repository's CI is shown. Windows are sent each change to it; a phone, which is never sent anything, asks for it.

[[crates/scribe-server/src/ipc_server.rs#CiViews]] keeps, for each root, the
heads on show beside the heads dismissed. Every delta passes
[[crates/scribe-server/src/ipc_server.rs#publish_ci_run_delta]], which puts a
`Set` among the root's heads by
[[crates/scribe-common/src/protocol/ci.rs#show_ci_head]], the same function a
window applies to what it is sent, so the two cannot come to differ: a head
already shown is replaced where it stands, a new one drops finished heads
but never a run still going, and at most
[[crates/scribe-common/src/protocol/ci.rs#MAX_CI_TRACKED_HEADS]] remain. Only the owner can dismiss a shown head. If local viewers join, the first local participant by monotonic ID remains the owner. Later updates stay hidden. On attach and workspace changes, [[crates/scribe-server/src/ipc_server/ci_replay.rs#CiSubscription]] replays unexpired heads and clears lost roots. Disabling tracking drains the entire view, including heads no longer being polled.

A finished head has a stated time on show.
[[crates/scribe-common/src/protocol/ci.rs#CiRunState#shown_until_epoch_secs]]
counts from the server's observation time, falling back to the latest workflow update for older messages: ten minutes for one that passed or was
cancelled, a day for one that failed or whose runs the server lost track
of, and no end for one still going.
[[crates/scribe-server/src/ipc_server.rs#spawn_ci_view_sweeper]] looks every
half minute and [[crates/scribe-server/src/ipc_server.rs#retire_ci_heads]]
takes out each head whose time is up and sends its `Cleared` to the windows
showing it. News of a head whose time was already up is shown nowhere, and
takes off show any older news of that head: a run the server lost track of
a day ago would otherwise read "running" from its last good report for good.

Until 2026-12-20 nothing ended a finished head but a newer push or the
owner dismissing it. The tracker forgets a settled head two minutes after it
settles and tells nobody, so a band stayed for as long as the window did,
and a phone, which cannot dismiss, would have shown "passed" for a push days
old. The successor seeds its view from active windows before accepting attachments, including dismissals recorded before a first poll. A settled window does not survive handoff. Desktop clients rebuild from replay after Welcome and apply the same lifetime via [[crates/scribe-client/src/ci_bar.rs#CiRunBars#retire]].

### Clipboard Gating

OSC 52 clipboard reads and writes from PTY-side programs flow through a per-session policy engine before reaching the host clipboard (spec 010). The in-memory `ServerClipboard` buffer is gone; the host clipboard is now the single source of truth.

The session's alacritty `Term` is constructed with  which sets `osc52: Osc52::CopyPaste`; the upstream default (`OnlyCopy`) silently drops OSC 52 read sequences inside the terminal core, so without this override `ClipboardLoad` events would never reach the gating layer and prompt mode would appear broken even though writes still worked. Scribe's own  is the only policy gate; alacritty is configured as a pass-through forwarder.

Each session's PTY reader holds a  snapshot of `terminal.clipboard.*` (read mode, write mode, max write bytes, focus-gate, burst window). The `SessionEvent::ClipboardStore` / `ClipboardLoad` arms branch on the relevant axis ( and ): on Allow the server forwards `ServerMessage::ClipboardBridgeWrite` or `ClipboardBridgeReadRequest` to the attached client; on Deny it silently drops writes and replies an empty OSC 52 payload for reads; on Prompt it allocates a monotonic  and emits `ServerMessage::ClipboardPromptRequest` to the client, parking the pending op in `pending_clipboard_prompt` until the user resolves the overlay. Oversize writes (`text.len() > max_write_bytes`) are silently dropped before any prompt or bridge dispatch (FR-009 / FR-015); the rejection emits a `tracing::debug!` line carrying the payload size, configured cap, write mode, and selection target so operators can observe the cap firing on demand without a PTY-side surface (UX-002). The cap check is positioned ahead of the policy branch, so it covers Allow forwards, Prompt prompts, burst-reuse hits, and the deferred-queue drain uniformly.

The Prompt path implements the full FR-016 / FR-017 burst-state machine. When an OSC 52 event arrives while the 's `outstanding_prompt` field is set and the in-flight prompt is for the same op, the request is enqueued onto `pending_for_prompt` (a  vector bounded at `MAX_PENDING_FOR_PROMPT` = 64). Same-op requests beyond the cap, and mismatched-op requests arriving while a prompt is open, fall back to the silent-drop / silent-empty-reply path with a `debug!` log so the cap is observable. With no prompt in flight, the reader consults `last_decision` via : when the cached `(op, decision, Instant)` matches the new op and is still within `policy.burst_window_ms` (default 500 ms), the decision is replayed without re-prompting via  /  (FR-017). Otherwise a fresh prompt opens.

On prompt resolution,  clears `outstanding_prompt`, records `(op, decision, now)` into `last_decision`, applies the decision to the originating pending op, then drains every deferred same-op request out of `pending_for_prompt` and replays the same decision against each one. `AlwaysAllow` / `AlwaysDeny` decisions from the owning machine also mutate the in-memory `policy.{read,write}_mode` on the matching axis (from a remote controller they are kept per device instead, see [[server#Sessions#Clipboard Gating#Always from a remote controller]]) so the next OSC 52 op outside the burst window already sees the persisted mode; the eventual `ConfigReloaded` round-trip is idempotent against the same value. `DenyOnce` / `AlwaysDeny` are reused identically to their allow counterparts so a tmux-style "no, deny everything" choice silences the burst rather than re-prompting per op.

Prompt resolutions and host clipboard read replies travel back into the reader task over a per-session  channel; the client message dispatcher fans `ClientMessage::ClipboardPromptResponse` and `ClipboardBridgeReadReply` onto every session attached to the window, and each reader task matches replies against its own `PromptId` issuance and against the connection it sent the request to, so stale or mis-routed responses are harmless. Each read keeps its own alacritty formatter so the OSC 52 reply uses that query's selection and terminator, including when the reply is empty.

#### Who a request goes to

A copy, a paste request, and the prompt for either go to one connection: the one driving the session, which is the desktop that typed into it last. With nobody driving, it is the window's controller.

[[crates/scribe-server/src/ipc_server.rs#clipboard_target]] picks it for every write and every read. A program copies because someone told it to, and the text belongs on the clipboard of the machine they told it from; a program that asks for the clipboard is pasting for the same person. A key, paste or mouse press, release, drag or wheel report counts as typing when the PTY accepts its first byte. The input transaction holds the sink lock across that nonblocking write and [[crates/scribe-server/src/ipc_server/output.rs#AttachedSinks#note_typed]], so a copy made in response sees the new typist, while a blocked or failed write leaves the previous typist in place. Focus reports mark nobody, and neither does input that is only reports of the pointer moving with no button down, in a session whose program asked for them (DECSET 1003) ([[crates/scribe-server/src/ipc_server/pty_input.rs#is_pointer_motion]]): the program still gets them, but a pointer passing over a window is nobody using it. The mark goes with the sink, so a connection that detaches, is displaced or leaves is forgotten, and after a server upgrade nobody is driving until someone types.

Whoever is picked must, at that moment, belong to the share of the window the session is in, be attached to the session, and have advertised `clipboard_gating` ([[crates/scribe-server/src/ipc_server.rs#may_receive_clipboard]]). A desktop that typed last and fails one of these is passed over for the one that typed before it, and in the end for the controller under the same conditions. The same test is made again when a frame is queued ([[crates/scribe-server/src/ipc_server.rs#send_clipboard]]), under the share's lock, so a displaced connection cannot be sent one after its notice.

| Window | Who gets a copy and is asked for a paste |
|---|---|
| Created by a remote desktop, only it attached | That desktop |
| The same, after the owning machine opened it by itself | The remote desktop, until someone at the owning machine types in it |
| Shared, both sides typing | Whoever typed last |
| Shared, nobody has typed | The owning machine |
| Take control | The controller, the only one who can type |
| A second client on the owning machine | As any other participant; it is the same machine's clipboard |
| Its tab mirrored in another window | No difference: a mirror is the same connection |

A phone is never picked. It is no participant of a window and its session protocol has no clipboard frame; what it types marks nobody, and while it holds a session's control OSC 52 is refused outright. This departs from spec 015 FR-013, which sent every request of a shared window to the owning machine: since that machine opens the windows remote desktops create ([[client#GPUI Overlays#Window Manager#Remote-created windows open here]]), the rule put every copy a remote user made on a clipboard in another room.

A session has one prompt at a time, and the requests behind it wait for an answer about one connection's clipboard. A request for anyone else ends it and any outstanding bridge reads, denied once, as if its connection had left ([[crates/scribe-server/src/ipc_server.rs#supersede_clipboard_requests]]). The next driver need not wait for the previous one, and a late answer adds no reply. That holds for a request served with nobody asked too. A read for the connection the open read prompt is on waits for its answer even when the policy would now read it unasked.

A copy is served as the write policy says unless the receiving device has said “always deny” to writes. A read tells a program what a clipboard holds, so an "allow" for reads, configured or answered on the owning machine, covers only the owning machine's clipboards and that of a remote desktop that controls a window the owning machine is not in ([[crates/scribe-server/src/ipc_server.rs#may_read_unasked]]). A remote desktop typing in a window the owning machine is in too is a guest there: it is prompted as in prompt mode, and its own "always" ([[server#Sessions#Clipboard Gating#Always from a remote controller]]) is what spares it the next one.

#### Only the addressee answers

A prompt and a bridge read are each sent to one connection ([[server#Sessions#Clipboard Gating#Who a request goes to]]), and only that connection's answer is taken ([[crates/scribe-server/src/ipc_server.rs#is_clipboard_addressee]]).

The bridge echoes request ids, but [OSC 52](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html) carries only the selection and its data. So a program matches replies to its queries by order alone, and the server queues them in that order. A client answers in the order it was asked, but gives up its oldest job when more than 64 wait. It answers a read it gives up as unavailable; clients before that only dropped it. [[crates/scribe-server/src/ipc_server.rs#handle_clipboard_bridge_read_reply]] therefore answers any earlier read still open empty before it passes an answer on, and ignores a late or repeated answer.

Each session has at most 65 bridge reads outstanding: one prompt's read and its full burst. A read that has to be answered empty at once (denied, headless, or beyond a queue's bound) first ends every read still waiting, empty and oldest first ([[crates/scribe-server/src/ipc_server.rs#finish_clipboard_reads_empty]]). An open read prompt stays open and decides the reads that follow, so a program flooding reads cannot make the user's “always deny” arrive too late to count. The prompt itself ends only with its addressee or when a request goes to someone else ([[crates/scribe-server/src/ipc_server.rs#cancel_clipboard_requests]]).

The answering frames reach the reader from any connection attached to the session, a guest of a shared window included, and a `PromptId` is a process-wide counter, so the id says nothing about who is replying. A guest who could approve the host's read prompt would have the host's clipboard handed to a program the guest is watching, and one who could answer the bridge read would choose what the program is told the clipboard holds. The reader records the writer each request went to and compares it, by pointer, with the writer the answer came from. An answer from anyone else is dropped and leaves the request pending for its addressee. It is logged at `debug` only, since a guest can send such answers as fast as it likes.

A request only its addressee may answer has to end when the addressee can no longer answer, or it would stay pending until the session ended, with every later read deferred behind it and its program left waiting. [[crates/scribe-server/src/ipc_server.rs#detach_sessions]] tells every session's reader when a connection disconnects, is displaced or is removed from its share, and [[crates/scribe-server/src/ipc_server.rs#sever_moved_session_routes]] tells a session that moves to another window about the participants of the window it left, and only those: the reader picks whom to ask per request, so it may already have sent a prompt into the new window when the notice arrives, and a notice naming its participants would deny the prompt just shown. The reader then answers a bridge read sent to that connection empty, and resolves a prompt sent to it, and whatever was deferred behind it, as denied once ([[crates/scribe-server/src/ipc_server.rs#handle_clipboard_addressee_gone]]). The denial is not kept for burst reuse, so the next request prompts whoever it goes to then. A decision that connection did make goes with it too, and in any case a cached burst decision is reused only for a request that would be sent to the connection that made it ([[crates/scribe-server/src/ipc_server.rs#reusable_clipboard_decision]]): otherwise a peer's "allow" would, inside the burst window, read the clipboard of an owner who had just taken the window back. A request raised when there is nobody to send it to takes the headless path at once, and the addressee is held weakly, so a parked request keeps no connection alive. The addressee's dialog is not dismissed when its request is cancelled, because there is no frame for that which older clients could decode; a click on it afterwards names a request that no longer exists and is ignored.

What a decision allows is served through the connection that made it ([[crates/scribe-server/src/ipc_server.rs#ClipboardVerdict]]): the bridge read or write goes to the connection that answered the prompt, or to the one a reused answer belongs to. The reader used to look up whom to serve again when it applied the decision, so a change in between sent one connection's "allow" to another's clipboard. A connection that has lost the session by then is served nothing: a write is dropped and a read answered empty.

The attach-time `clipboard_gating: bool` capability bit on `ClientMessage::Hello` and `ServerMessage::Welcome` () is recorded with the connection's other `Hello` capabilities ([[server#Startup#Connection Capabilities]]) and is one of the conditions on whoever a request goes to (feature 015 retired the former per-window gating map). When no connection meets them, all non-Deny arms short-circuit to the headless deny path (research decision 7): writes drop, prompts deny, reads reply empty.

`ConfigReloaded` () now snapshots the fresh `terminal.clipboard.*` policy via the server-local  and fans a `ClipboardCommand::RefreshPolicy` to every live PTY reader;  replaces `ClipboardBurstState.policy` in place so the next OSC 52 op resolves against the new mode without a server restart (FR-010). Any prompt that was already in flight when the refresh lands keeps its original op semantics — only subsequent ops see the new policy.

The X11 primary-selection branch and the FR-019 focus-gate-for-writes opt-in land in subsequent waves of the same spec.

#### Always from a remote controller

A remote controller's "always allow" or "always deny" is kept for its device and spares that device the next prompt; it never changes the session's own mode and applies to nobody else.

When the owning machine's user answers "always", the session's `policy.{read,write}_mode` changes: it is their session and their clipboard. A remote controller is a legitimate addressee too, usually the same person on another of their machines, and its "always" has to work for it. But it is an answer about that device's clipboard, so it is kept apart from the policy, in [[crates/scribe-server/src/clipboard_state.rs#DeviceAlways]], per operation and under the device's pinned id ([[crates/scribe-server/src/ipc_server/output.rs#ClientSink#remote_device]]: the `SHA-256(SPKI)` of the certificate the connection authenticated with, which [[crates/scribe-server/src/ipc_server.rs#serve_connection]] records on every remote connection's sink). The device name it advertises is a label and is not used.

[[crates/scribe-server/src/ipc_server.rs#standing_clipboard_decision]] consults the record only for a read or write addressed to that device and not denied by the host. A device's "always deny" still applies when the host allows the operation, even after the device has the window to itself. For any other addressee, the owner after taking the window back or a different device, the record is ignored and the configured mode applies as if the answer had never been given, so a peer's answer never outlives its control and never opens the host's or another device's clipboard. The same device on a new connection is recognised by its id and keeps its answer.

A host config reload expires device grants and the cached burst answer. It preserves device denials: saving the owner's “always allow” for their own clipboard cannot lift another device's refusal. All records end with the session and are not carried across a handoff. A phone that takes the session while the prompt is on screen turns a grant into a single denial, whoever gave it; a refusal is recorded as given. [[crates/scribe-server/src/ipc_server/remote.rs#RemoteControl#revoke_trusted_device]] severs that device's connections even if the trust-store write fails. `ClipboardCommand::DeviceRevoked` cancels its outstanding requests and expires its grants and cached burst decision in every session. Only a confirmed pin removal also forgets its denials: otherwise the device can return without approval, and an allowing host policy must still respect its veto.

This replaces an earlier rule that took a remote controller's "always" as "once", which left someone controlling their own machine from another device prompted at every request.
## Program Resume

The server implements the terminal side of the Program Resume Protocol (OSC 7577): a program in a pane says which command brings it back after a restart, and a cold-restart replay may run it.

The specification is <https://www.superlogical.com/rex/docs/build/program-resume>. Pi reports through it, and any program may. A record is a command run later without the user typing it, which is a host action taken on a PTY program's word, so every step is gated: a token to be believed at all, and a trust rule to be run.

### Per-pane token

Each new pane gets a fresh `OSC7577_TOKEN` in its environment, and only a report whose `mac` proves knowledge of that token is believed.

[[crates/scribe-server/src/program_resume.rs#new_token]] mints 244 random bits per pane, so two panes never share one and text that merely passes through a terminal (`cat`, a log, `ssh`) cannot register a command. [[crates/scribe-server/src/session_manager.rs#build_pty_options]] always sets the variable, empty when the pane gets no token, so a pane can never inherit the token of a terminal the server itself was started in. The token is excluded from environment persistence and blanked from the crash dump; it crosses a handoff only because the successor serves the same live shell.

A pane gets no token when `terminal.program_resume.enabled` is off, when the user's shell is not one proven to take a command as data (anything but bash, zsh, fish, Nushell, and PowerShell: the syntax of an unrecognised shell would be a guess), or when the server runs as root without `allow_root`: a program that kept the token but has fewer rights would otherwise have its command run with root's.

[[crates/scribe-server/src/session_manager.rs#SessionManager#set_program_resume_policy]] installs the applied policy at startup and on reload. Every spawn uses it, subject to the root rule. An actual local replay must **also** pass [[crates/scribe-server/src/config.rs#CurrentConfig#file_allows_resume]]: a revoked rule, an unreadable file, or a newly blank or removed file awaiting its second look refuses the command even before a watcher reports the edit. The spawn checks both policies when preparing the launch, after any wait for environment restoration and with no further await before spawning the PTY. The disk check can only veto the applied policy. Ordinary creates do not read the file for Program Resume. A failed startup disables the protocol ([[server#Configuration#Startup fallback]]).

### Verifying a report

A report is ignored unless its `mac` and `time` check out, and rejected, which drops its owner's records, when it is verified but malformed.

[[crates/scribe-pty/src/metadata.rs#MetadataParser#parse_program_resume]] hands the body on untouched and only when it arrived whole: a body holds no `;`, so it is exactly one OSC parameter, and one past 16 KiB cannot be verified. [[crates/scribe-server/src/program_resume.rs#verify]] then checks the SHA-256 over the bytes before `:mac=` plus the token, and that `time` is within 60 seconds of this clock, before reading anything else. Until both hold nobody is known to have sent the report, so it changes nothing.

A verified report is parsed strictly: a malformed or repeated pair, both or neither of `argv` and `clear`, a `need` naming a key this server does not implement, bad base64 or padding, a control character, a relative program or `cwd`, or more than 256 arguments rejects it. Rejecting removes the owner's records because the program's command has still changed, and an older one must not be resumed in its place.

### Records and their owners

A session keeps at most one record per reporting process, and the newest one whose owner does not descend from another record's owner is the command that would bring the session back.

[[crates/scribe-server/src/program_resume.rs#ProgramResumeState]] lives on the session. A report naming a process that is gone or belongs to another user is not kept ([[crates/scribe-server/src/ipc_server.rs#resume_owner]] sends signal 0 and records the start-time identity). A report older than the last one accepted for the same process is ignored, so a replayed capture cannot undo a newer command inside the window. A report without a `cwd` key takes the reporting process's own directory.

A program is expected to bring back what it started, so [[crates/scribe-server/src/program_resume.rs#ProgramResumeState#current]] never chooses a descendant's record while its ancestor's is kept, whichever of the two reported first. The descendant's becomes eligible again when the ancestor's goes. Each record stores the pid and start-time identity of every process above its owner, read by [[crates/scribe-server/src/child_identity.rs#read_ancestors]] when the report is accepted, because a process whose parent exits is moved elsewhere. A repeat report from the same process keeps the longer chain for the same reason. The identity keeps a recycled pid from passing for an ancestor, and the walk stops after 64 processes or at the first one this user cannot look up. The chain crosses a handoff as one more named key of the record: absent from an older sender it is empty, and an older receiver ignores it and chooses the newest record.

A program that exits should send `clear`, but one that is killed cannot. [[crates/scribe-server/src/ipc_server.rs#sweep_program_resume]] looks each owner up every two seconds with no lock held and drops the record of one that has been gone for two more. The grace matters at logout: a program can exit a moment before the server does, and that record is exactly the one the next start needs.

Whenever the session's command changes, local clients that advertised `Hello.program_resume` are sent [[protocol#Protocol#Server Messages#Metadata|ResumeProgramChanged]]; `SessionInfo.resume_program` carries the same value on a list reply. Neither reaches a remote connection: like the launch id, a resume command is this machine's to keep, and its arguments were never put on screen. The capability bit is cleared for a remote connection when its `Hello` is read ([[crates/scribe-server/src/ipc_server/capabilities.rs#ConnectionCaps#served_to]]), so [[crates/scribe-server/src/ipc_server/output.rs#OutputSink#compatible_message]] withholds the frame from it like from any peer that never advertised it. The client, not the server, persists it: see [[client#Client#GPUI Client Spike#Cold Restart Restore#A program's own resume command replays alone]].

### Running a resume command

A replayed command runs only when `terminal.program_resume.trust` names it, reaches the shell as data, and replaces every other launch intent whether or not it runs.

`CreateSession.resume_program` is the replay. [[crates/scribe-server/src/session_manager.rs#SessionLaunchRequest#normalize]] clears `ai_launch`, `shell_tool`, and `command` beside it: the program said how it comes back, and starting it any other way could bring it back without the restrictions it was run with (a read-only tool list, another profile). So a command that is not trusted, whose reported `cwd` no longer exists, or that arrives while the protocol is off starts a plain shell, and the creator is told with `ResumeProgramChanged { program: None }` so it drops the record.

A trusted command runs through the user's own shell after its startup files, where `PATH` is set. [[crates/scribe-server/src/session_manager.rs#resume_exec]] supplies a fixed command text per shell, so no shell source is ever built from an argument: `$(reboot)` stays text. Each form runs the program found on `PATH` rather than a function, alias, or builtin of the same name (`\exec "$@"` for bash, `\command "$@"` for zsh whose `exec` would run a function, `command $argv` for fish), and ends the tab with the program, as an AI tab does.

Bash, zsh, and fish get the arguments behind that text as positional parameters. Nushell and PowerShell take none there, so [[crates/scribe-server/src/session_manager.rs#stage_resume_args]] writes the argv as JSON to a private one-use file under `resume-args/` beside the server socket, and `SCRIBE_RESUME_ARGS_FILE` names it. An environment variable holding the arguments themselves would be inherited by whatever a startup file starts. The command text reads the file, removes it, unsets the variable, and then runs the program. The file shares its permissions and cleanup with the [[server#Env Persistence#Cold-Restart Restore-Apply|restored environment]], but an unread one is kept for a day: a startup file may wait for an answer, and a command whose file is gone ends the tab. [[crates/scribe-server/src/session_manager.rs#SessionManager#expire_leftover_resume_args]] gives files an earlier server left unread the rest of that day at every start, because the timers that would have removed them ended with it. If the file cannot be written the command is not run and a plain shell starts. A missing program or file ends the tab with an error.

Nushell runs the text the way it runs an AI tab's command. PowerShell starts the program through `ProcessStartInfo`, because its `&` expands `*` and `~` in an argument, and drops the integration script, whose `-File` would swallow the `-Command`. The command text of every PowerShell launch, AI tabs included, therefore applies and removes the restored environment itself, before the program is looked up on `PATH`, as it does for zsh and fish.

The session keeps the command it was launched with as its record until any program in the pane reports for itself, so a second restart before that report still resumes it.

A replay is taken from this machine's own clients only. A remote peer is never told a resume command, so one in its `CreateSession` is not a record this machine kept: [[crates/scribe-server/src/ipc_server.rs#CreateSessionRequest#without_remote_resume]] drops it together with the launch intents beside it, and the pane starts a plain shell exactly as for an untrusted command.

The state rides a handoff as one more named key of the session record, `program_resume`, defaulted when absent: a predecessor that predates it hands over panes with no token, and an older successor ignores the key and stops believing reports.

## Workspaces

A `WorkspaceId` identifies a physical region in a window. Path-based tab groups share that identity, session membership, and accent.

### Session Membership

Sessions join a workspace at creation, `MoveSession` re-keys one into another workspace, and `CloseWorkspace` removes a collapsed region's workspace.

The client's workspace-split flow seeds its session through the old workspace and re-keys it with `ClientMessage::MoveSession` once the new region's pane adopts it — [[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#move_session]] moves the membership and the live-session record follows, so `SessionList`, CWD auto-naming, and handoff persistence all agree with the client's regions. [[crates/scribe-server/src/ipc_server.rs#handle_move_session]] asks, under the write guards that move it, whether the window owns the session and, for a peer, whether the target belongs to another window and whether the peer is still in the window, under the share guard taken between them. A peer could otherwise file its session in the host's workspace, and a transfer or takeover that won the wait for the locks was undone. A collapsed region's `CloseWorkspace` removes the workspace via [[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#close_workspace]]. Both variants were protocol TODOs the server silently dropped until 2026-08: every split workspace stayed empty server-side, so an upgrade handoff restored sessions pooled into each window's first workspace and the split layout flattened.

### Destructive close refusal

`CloseWorkspace` naming a workspace that still has sessions is refused rather than honoured: a truthful close only arrives after the region's sessions ended, so a close with live members means the sender's layout is stale.

The failure this guards against is real: a leftover pre-update client redialing across a server upgrade imposed its collapsed layout back onto a reconnecting window and closed seven rebuilt workspaces in one burst, unlinking their live sessions into an unlisted limbo no `SessionList` could show. [[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#close_workspace]] now removes only an empty workspace and logs a refusal warning otherwise; the stale sender at worst renders fewer regions than exist, which the next `SessionList` corrects.

A remote connection's close is dropped at dispatch when the peer no longer belongs to its window ([[server#Startup#Frame Policy Tables]]), and by [[crates/scribe-server/src/ipc_server.rs#handle_close_workspace]] when the workspace is a leaf of another window's tree, the same [[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#accepts_remote_session]] test that bounds where a peer may launch a session. A local connection's close is not checked against the window it names.

### Auto-Naming

[[crates/scribe-common/src/config.rs#workspace_project]] matches the session's CWD against the configured roots in order. The first directory below the matching root supplies both the name and the project path (`root / name`).

Project matching is lexical. It does no filesystem I/O and rejects `..` in the relative path.

[[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#active_tab]] reads `session_ids[active_tab_index]` from the owning window's leaf. Only that tab's root session controls the region's name, Beads project and CI visibility. A focused split pane or inactive tab cannot rename the region. Before a leaf is reported the seed session supplies the default. An invalid selection, a session outside the region or window, or an unknown or unmatched CWD clears the project. `WorkspaceNamed` signals a clear with an empty name and no root.

The server retains each session's derived project. A selection change therefore updates `WorkspaceNamed` and reconciles CI immediately without waiting for another `cd`. Moves recompute both affected regions before their `SessionList` refresh. [[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#workspace_names_for_window]] includes distinct inactive tab projects in strip order for window discovery, without granting access to their boards or CI details.

Handoff activation rebuilds projects from admitted sessions' stored CWDs and the restored tree, not the predecessor's cached names. `ConfigReloaded` re-evaluates live CWDs or their process fallback against the new roots, including inactive tabs.

### CWD Fallback Detection

Fresh sessions seed `CwdChanged` from the effective absolute PTY launch directory.

[[crates/scribe-server/src/ipc_server.rs#handle_subscribe]] replays the current CWD once per distinct attached session in each request. A subscriber can miss a CWD sent before attach, so even a cached report goes to that subscriber. For an unconfirmed launch directory the server probes `/proc/{pid}/cwd` on Linux or `proc_pidinfo` on macOS. A reported CWD remains authoritative across handoff: subscribing to a restored nested shell must not replace its directory with that of the outer process. A changed result is stored and sent once to all attached viewers instead of also replaying it to the subscriber. A concurrent shell report wins. A title change without OSC 7 still probes the process for later changes.

### Accent Colors

Workspaces cycle through an 8-color palette (indigo, cyan, emerald, rose, amber, lime, pink, cyan) as they are created.

### Per-Window Trees

Each connected window can report its workspace split layout via `ReportWorkspaceTree`. The server persists these trees for handoff and reconnection. A legacy global tree is supported for backward compatibility.

The reported tree's leaves carry per-tab `session_ids`, per-tab pane split trees, and the per-workspace `active_tab_index` — the server uses the selection to resolve the region's active project and ships the tree back unchanged on the next `SessionList`. Clients are responsible for reporting the tree after every layout-mutating action (split, close, tab switch, divider drag), which guarantees the server's stored tree is fresh enough that the next handoff or reconnect round-trips the user's focused tab.

#### Session order follows the reported tree

Verifies  answers in the order the window itself reported, so a reconnecting client whose tab strip is built from `SessionList` gets the user's order rather than a hash order.

The window's tree leads, region by region and, inside a region, tab by tab. A session created since that report follows the ones the tree names instead of displacing them, and another window's sessions never leak in. Walking `self.workspaces` — a `HashMap` — as the only source made a multi-region window's tabs come back grouped differently on every server process.

### Window Assignment

A connecting client's `Hello` resolves to one window through [[crates/scribe-server/src/ipc_server.rs#resolve_window_assignment]], which also names the still-unconnected session windows the client should fan out as separate processes.

A named `Hello` claims that window when no current client owns it — the ordinary bootstrap, which names the window id of the cold-restart snapshot it claimed, so identity, layout, and geometry all line up. An unnamed one (a launch that found nothing claimable) adopts an existing unconnected window instead of minting a new id, and that pick is taken over [[crates/scribe-server/src/ipc_server.rs#windows_in_stable_order]] rather than straight over the `HashSet` of windows with sessions: hash iteration order made the adopted window arbitrary per process, and the adopting client then wrote its opening default over that window's saved geometry.

If a local named claim finds its window connected, it falls through to the same different-window assignment unless `Hello.join_window` explicitly requests a share join. A restore claim alone never proves join intent.

#### Adoption order is stable

Verifies an unnamed `Hello` adopts the same window and fans the rest out in the same order however the window set was built, which is what lets the adopting client line up with the window it landed on.

The set is walked in window-id order, so two sets holding the same ids resolve identically, and `other_windows` follows in that same order rather than in a hash order that changed on every server process.

## Workspace Transfer

[[crates/scribe-server/src/ipc_server.rs#run_workspace_transfer]] owns the
capability-gated, idempotent `TransferWorkspace` transaction.

It holds the [[crates/scribe-server/src/workspace_transfer.rs#TransferGate]]
across validation, env staging, commit, viewer refresh, and ledger write. The
same gate now serializes existing-window workspace moves. The handoff/state-dump
snapshotter and agent world capture take it too, so those readers see strictly
old or new state.

### Transfer gate and ledger

The gate retains the most recent 64 transfer or move outcomes in one shared
capacity-bounded order.

Every success and typed refusal is recorded; retrying the same operation id
returns it without re-running validation. Move records also retain whether the
source shell closed, so a lost-ACK retry replays both `WorkspaceMoveResult` and
`WindowClosed`. Handoff state carries the ledger with `#[serde(default)]`; the
phase-1 transfer entry map remains decode-compatible. A latched handoff refuses
new transactions, and handoff failure clears the latch.

A move record also keeps the request it answered (source window, workspaces,
target window, operation), and only a retry, meaning the same `move_id` and the
same request, replays it. The ledger is shared by every client and outlives
them, so a move id is only as unique as whoever minted it: clients that
numbered moves from 1 per launch had every move after a restart answered with
an earlier client's recorded `Moved`, and nothing moved. A reused id carrying
a different request is new work; it runs, is logged, and its own result is the
newest match for its own retries. Entries an older server recorded have no
request and still replay by id alone until capacity evicts them. Transfer ids
need no such check: they are derived from the fresh destination `WindowId`, so
two different transfers cannot share one.

### In-gate commit

The request carries ids only; the server derives and commits both post-move
trees plus session ownership.

[[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#transfer_workspace]]
extracts the authoritative leaf through the shared tree operation. Registries
are acquired live sessions → window shares → workspace manager; env owner
coordinates and source sinks change before any guard releases.

### Typed refusals leave state byte-identical

Every pre-commit failure returns a typed `WorkspaceTransferResult::Refused` and
leaves authoritative source state unchanged.

Reasons cover unknown or foreign workspace, missing control or capability,
sole workspace, target collision, handoff, and env staging. Commit-time
revalidation failure discards staged target env copies before refusing. The
request check and the commit-time recheck of both transfers answer through
[[crates/scribe-server/src/ipc_server.rs#validate_transfer_control]] in one
order — capability, window control, then target collision — so a participant
without control is refused `NoWindowControl` whatever target id it names.

### Staged env re-bind

[[crates/scribe-server/src/env_store/store.rs#stage_envelope_transfer]] stages
existing DEK and sealed bytes at target coordinates before commit.

Source coordinates remain untouched until commit. Keystore or filesystem
failure becomes `EnvironmentRebindFailed`, never a generic error. After commit,
old copies are deleted best-effort and persist schedulers restart on the target.

### Viewer severance and authoritative ownership

Commit severs every source participant's moved-session sinks, which ends their
attachments, then refreshes each over existing `SessionList` frames.

The same commit revokes any mobile input lease on each moved session and drops
its resize pacer's pending size, whether or not another sink remains: both
belong to the window the session left, as in
[[server#Workspace Move#Share route migration]].
[[crates/scribe-server/src/ipc_server.rs#rehome_session]] is that per-session
commit, the single copy `TransferWorkspace`, `TransferTab` and a cross-window
`MoveWorkspace` all call, so a new duty of a moved session is added once.

Session-addressed key, resize, search, and close mutations re-check
authoritative session→window ownership, so a stale source frame for a re-homed
session is dropped in every share mode.
[[crates/scribe-server/src/ipc_server.rs#session_route_window]] resolves the
same mapping for session-INITIATED routes: a PTY reader keeps the window it
started under, so its OSC 52 gating and prompt target are resolved per send and
fall back to the start window only for sessions the manager never mapped.
Active agent leases are re-announced after commit and resolve to the
destination window.

### Strict pre/post snapshots

[[crates/scribe-server/src/handoff.rs#serialize_state]] and transient agent-world
capture take the transaction gate before their ordered registry reads.

A snapshot that begins first completes as pre-state; one arriving during a
transfer or move waits and captures post-state.

## Workspace Move

[[crates/scribe-server/src/ipc_server.rs#run_workspace_move]] owns the
capability-gated, idempotent `MoveWorkspace` transaction.

Source and target window control are validated before env staging and
revalidated under the gate at commit. The server advertises `workspace_move`
for edge insertion, swap, and the same-window tab-subtree operation.

### Edge insertion

[[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#move_workspace]]
extracts the authoritative source leaf and inserts it at the target edge.

Shared tree operations preserve workspace/session, tab, pane-tree, and
active-tab payloads while deterministically re-equalizing split ratios. Live
PTYs are re-owned in place; no session is created.

### Bidirectional swap

A swap is one gate-held bidirectional commit, not two chained moves.

The manager joins cloned source and target trees under a temporary root, uses
the shared leaf-swap operation once, then stores the two children. Both window
shapes and outgoing slots remain fixed while session ownership and env
coordinates flip in both directions.

### Sole-source reattachment

An edge move may detach the source window's only leaf.

Commit removes the empty source tree and `WindowShare`, moves its live sessions
directly into the populated target, and records `source_closed` beside the
result. The requester receives `WorkspaceMoveResult::Moved` followed by
`WindowClosed`; retries before or after handoff replay both acknowledgements. A
sole-source swap returns the specific `SoleWorkspace` refusal.

### Atomic tab-subtree transfer

`WorkspaceMoveOperation::MoveTab` reuses the workspace-move capability, gate, result ledger, and full-state refresh for one tab/pane subtree, inside one window or into another.

[[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#move_workspace]] extracts the tab root and its parallel `pane_trees` entry as one subtree, derives every child `SessionId`, inserts the untouched payload at `target_index`, and re-files all of those live sessions under the target workspace in one mutable borrow. No PTY, scrollback, program, window owner, env coordinate, sink, attachment, or agent route changes.

The source leaf keeps its shown tab by identity, clamping successor-then-predecessor only when the moved tab was active. The destination always shows the moved tab at its inserted slot, whether or not it was active in the source: a tab the user just dropped is the one they want to see, and leaving an inactive arrival hidden behind the destination's current tab read as a drop that did nothing. A source leaf that loses its last tab is extracted only when the moved subtree accounts for every session in that workspace, then its empty workspace record is retired after commit. Refusal, including an invalid root/index or a handoff in progress, happens against cloned trees before any registry mutation.

For a same-window move the finalizer emits one full `SessionList` (and, when the window is shared, one full `ShareRoster`) for the surviving window. Its existing routes remain attached: there is no env staging, severance, destination attach, or activity re-broadcast.

A `MoveTab` whose `target_window_id` names another window is the cross-window form, and it additionally requires the participant's `tab_transfer` capability ([[crates/scribe-server/src/ipc_server.rs#validate_workspace_move_control]]). It runs the same machinery a cross-window workspace move does: the moved sessions' env envelopes are staged against the destination window before commit, [[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#move_workspace]] stores both windows' derived trees and re-keys every moved session's window, the routes into the source window are severed as in [[server#Workspace Move#Share route migration]], and both windows get the full refresh. The live sessions are then re-filed into the destination workspace. When the moved tab was the source window's only tab, the source tree is removed and the window closes after commit, exactly as a sole-workspace reattach does.

### Tab tear-out into a new window

`ClientMessage::TransferTab` moves one tab subtree into a freshly claimed window, sharing `TransferWorkspace`'s gate, idempotency ledger, env staging, severance, and finalizer.

[[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#transfer_tab]] has two branches. A tab that is its workspace's only tab takes the whole workspace through `transfer_workspace`, so its identity, name, and accent travel with it and a window's only workspace is refused `SoleWorkspace`. Any other tab gets a freshly minted workspace whose name and project root come from the moved root session's server-known CWD through the same roots rule `on_cwd_changed` uses, and the target window's tree is a single leaf holding that tab and its pane tree. Either way every moved session is re-keyed to the target window before the result is recorded, so the client's claim of `target_window_id` lists the new workspace's metadata on its first `SessionList`. Refusals are the existing `WorkspaceTransferRefusal` set plus `CapabilityAbsent` for a participant without `tab_transfer`, and all of them are decided against clones before any mutation.

### Share route migration

[[crates/scribe-server/src/ipc_server.rs#sever_moved_session_routes]] severs
every route a moved session had into the window it left, before any
destination participant can address it.

Both windows' participant lists are swept for every moved session, so a swap is
symmetric without tracking direction: their sinks go, any attachment left on
the session is revoked, and the resize pacer's pending size is dropped
unconditionally — it belongs to a report from the window the session left. Only destination participants can
then attach, because
[[crates/scribe-server/src/ipc_server.rs#filter_attachable_sessions]] admits an
attach only from the authoritative owner window; the move itself installs no
sink, so the destination's own `AttachSessions` remains the one attach path.

After commit each surviving window's participants receive one full
`SessionList` (with its tree) and then one full `ShareRoster` — never a partial
delta — and session-initiated routes follow ownership rather than the window
the session started in
([[server#Workspace Transfer#Viewer severance and authoritative ownership]]).
Focused server fixtures assert this order for both local holders and remote
requesters after a symmetric swap, including discarded pending requests and
retained destination holders; the production-socket fixture adds the
network-isolated edge/swap/sole-source and upgrade-replay path.

### Typed refusals

Every pre-commit move failure is typed and recorded.

Reasons cover capability, source/target control, target availability, workspace
ownership, handoff, and env staging. Only the local owner of BOTH windows may
initiate: a remote participant holding input control is refused
`NoSourceWindowControl`. Fallible env copies are staged in both directions
before commit; revalidation failure discards them. No refusal changes live
sessions, workspace/env ownership, shares, handoff state, or agent-world
routing.

## Beads Flow source cache

The cache retains the full parsed list beside its paintable snapshot, so Flow
needs no additional `bd` command.

A successful `bd list --all --limit 0 --skip-labels --sort created` refresh
produces one [[crates/scribe-server/src/beads_board.rs#CachedBoard]]: its
paintable five-queue snapshot and the complete parsed list share the same cache
generation. The source list retains the native `parent` id, every typed
`blocks` dependency (including an edge whose blocker is already closed), and
node metadata `assignee` plus `updated_at`. The board still derives open
blocker lane placement from `bd blocked`; retaining historical closed edges does
not alter classification or totals.

This is deliberately one list result, not another `bd` command. The graph needs
no extra invocation because the list already answers it: `bd list` returns the
native `parent` id and typed `blocks` dependencies *including satisfied ones*,
and the parse simply used to discard all three. Retaining them is what lets the
epic subgraph ride the existing cache generation, so Flow graph assembly cannot
see a graph from a different tracker read than the board card that opened it,
and a second subprocess never enters the interaction path.

Satisfied edges are the reason the full list is retained rather than a
blocked-only view. `bd blocked` reports what still blocks; a dependency graph
that omits a closed blocker draws a false picture of what an issue waited on.

Missing assignee and timestamp fields default safely; `updated_at`
stays an opaque string because only the client presents relative time, so a
tracker timestamp outside the expected ISO form cannot make the board
unavailable — [[client#Client#Beads Flow Layout Engine]] owns that formatting.

### Flow graph admission

[[crates/scribe-server/src/ipc_server.rs#handle_request_beads_epic_graph]]
reuses the exact local-owner, `SingleController`, and workspace-root gate from
[[crates/scribe-server/src/ipc_server.rs#beads_detail_request_root]]. A remote,
shared, displaced, or wrong-workspace requester receives no graph, and
[[crates/scribe-server/src/ipc_server.rs#handle_client_hello]] advertises
`Welcome.beads_flow` only to that same eligible owner.

[[crates/scribe-server/src/beads_board.rs#BeadsBoardCache#epic_graph]] reads
only the retained source. Admission is one server-side predicate rather than
degenerate-case handling spread through the renderer, so the client only ever
receives a graph it can lay out. Every refusal is logged and sent as typed
`NoGraph`, never as a partial graph, because an epic that never opens has to
stay diagnosable from the server alone.

Each refusal earns its place for a different reason:

- **Absent or empty epic** — there is nothing to rank. This is also the ordinary
  answer for a card whose `parent_epic_id` names an epic in another workspace's
  root.
- **Cycle** — longest-path ranking requires acyclicity and would not terminate.
  `bd` refuses to store one, so this guards the algorithm rather than a shape
  the tracker can actually produce.
- **Disconnected member** — a node with no edge in either direction has no
  defensible rank, and placing it arbitrarily would assert an ordering the data
  does not support.
- **External blocker** — an edge leaving the epic cannot be drawn inside it, and
  silently dropping it would show a node as ready when it is not.
- **Over 200 members, or over 16 `blocks` edges from one member** — the bound
  that keeps layout inside its frame budget. There is deliberately no partial
  graph: serving a truncated one could cut the opened card out of its own
  picture.

The bound is the epic subgraph's own, independent of the board's per-queue paint
cap. That separation is the point — the full retained list means a closed epic
member falling past the board's 200-card Done cap still appears in Flow, where a
graph assembled from the painted snapshot would have silently holed the epic.

A write advances the cache generation before its authoritative refresh,
so `graph_source` refuses to serve the preceding source generation during that
interval. The client's own fence is the other half of that guarantee — see
[[client#Client#Beads Flow Layout Engine#Flow mode entry, exit, and scrolling]].
Refusals are asserted end to end by
[[test#Test Harness#E2E Functional Tests#Real Beads Board Refresh#Flow epic admission]].

### Focused issue liveness

A `LiveSession` keeps ephemeral `focused_issue` state, not an assignee-derived
approximation.

[[crates/scribe-server/src/ipc_server.rs#set_focused_issue]] is the sole
registry seam, and [[server#Server#Hook Channel#Focused issue events]] is its
one writer: it silently drops an unknown session, writes the exact issue id for
a live one, and emits
[[crates/scribe-common/src/protocol.rs#ServerMessage]] `IssueFocused` only to
the local owner of that session's unshared `SingleController` window. A session
can have multiple output sinks while shared, so liveness deliberately resolves
the window owner instead of fanning out through the session writer; remote and
shared participants see neither set nor clear frames.

Routing every writer through one seam is what makes the join exact rather than
inferred. The issue id and the session id arrive from the same observation, so
the registry never has to decide whether a generated assignee slug names the
agent running in this pane. [[client#Client#Beads Flow Layout Engine#Reading liveness from a node]]
spends that guarantee: a missing halo is a gap in what Scribe observed, while a
false one would assert a process that is not there.

`None` is the clear shape. The metadata pipeline sends it after
`AiStateCleared`; clean session/window close, reader/child-exit finalization,
and client disconnect clear the registry while the session is still live, so an
attached owner cannot retain a halo for a dead or detached agent. The field is
not serialized into handoff state: no process restart or reconnect revives a
claim that was only observed locally.

## Beads issue writes

The server admits one typed issue mutation, serializes Scribe writers per project root, and publishes only tracker-confirmed state.

### Capability and admission

Write capability combines connection ownership with an installed `bd` executable; neither check substitutes for the other.

[[crates/scribe-server/src/ipc_server.rs#beads_detail_connection_available]]
admits only the local owner of a `SingleController` window. The workspace must
belong to that window and supply its project root. Remote, shared, displaced,
and foreign-workspace writers never reach `bd`; the server silently ignores
their frames. A missing or mismatched `expected_project_root` returns
`PreconditionFailed` to an authorized caller without invoking `bd`.
[[crates/scribe-server/src/ipc_server.rs#send_project_read]] rechecks the
window, region and root before queuing board, detail or graph replies.
[[crates/scribe-server/src/ipc_server.rs#send_beads_write_result]] instead
acknowledges an admitted write to its original owner even after a project
switch. The result echoes the request root, never the replacement project's path.

[[crates/scribe-server/src/beads_board.rs#BeadsBoardCache#write_available]]
advertises writes when executable discovery finds `bd` on PATH or a standard
user install path. Each write resolves it again, so disappearance returns a
typed `Failed` result without invoking a fallback binary.

### Serialized executor

One canonical project root owns Scribe serialization, fresh guard checks, argv validation, the write deadline, and result mapping.

[[crates/scribe-server/src/ipc_server.rs#handle_beads_issue_write]] resolves the
authorized project root, then calls
[[crates/scribe-server/src/beads_board.rs#BeadsBoardCache#write_issue]]. The
method canonicalizes the root and takes a standard-library advisory file lock
whose SHA-256 filename identifies that root under
`/tmp/scribe-beads-writes-{uid}`. Scribe verifies the directory and file are
owned by the effective uid and enforces modes 0700 and 0600.

Issue detail and issue writes wait on `bd`, so the connection's message loop
does not run them itself.
[[crates/scribe-server/src/ipc_server/beads_lane.rs#Lane]] queues both for one
worker task per local connection, and the loop reads the next frame at once.
Run on the loop, a card open or a drag held every keystroke of that window for
as long as `bd` took, up to its full deadline chain under load. One worker,
not a task per request, keeps them in send order: two quick writes to one
issue, and a detail read sent after a write, are served as the client sent
them. The lane holds 64 requests and a full lane makes the loop wait. The
board read is spawned on its own and the epic graph only reads the cache, so
both stay on the loop.

Every Scribe server process for that uid uses the same lock path. Different
roots use different files and proceed independently. Direct external `bd`
processes do not take Scribe's lock, so this is serialization among Scribe
writers, not a database-wide transaction boundary.

After entering the lock, the server runs a fresh `bd show` and compares each
supplied status and assignee guard. An explicit empty assignee means the issue
must still be unassigned. A mismatch returns `PreconditionFailed` without a
write. An external process can still race after that read because it does not
honor the Scribe lock.

[[crates/scribe-server/src/beads_board.rs#compose_write_argv]] maps every
[[protocol#Client Messages#Beads issue writes|typed verb]] directly to ordinary
`bd` argv without private compare-and-set flags. Claim, close, reopen, and
comments retain the official CLI's actor, start time, lifecycle, and event behavior.

The argv builder rejects an empty, dash-prefixed, or NUL-containing issue id,
priority above P4, and statuses outside `open`, `in_progress`, and `closed`. It
caps comment bodies at 64 KiB. An omitted guard means no precondition.

[[crates/scribe-server/src/beads_board.rs#run_bd_write]] requires a schema-1
success envelope and uses bounded stdout, stderr, process-group cleanup, and a
15-second write deadline. Nonzero exit, timeout, spawn failure, invalid argv,
and invalid success JSON map to `Failed`. Those paths do not advance the
generation or last-good board, and dropping the file releases the lock.

A `Failed` reason carries bd's message, never its JSON.
[[crates/scribe-server/src/beads_board.rs#bd_error_message]] reads the
schema-1 envelope's per-issue `data.failed[].error` first, then
`data.error`, then a bare `{"error": …}`, from either stream, pretty-printed
or on one line beside plain text; only then does it fall back to a plain
stderr line, preferring one that names an error over a usage banner. The
board read path uses the same reader for its unavailable message.

Queries and writes share one launcher,
[[crates/scribe-server/src/beads_board.rs#invoke_bd]]: argv prefix, working
directory, envelope mode, search path, process group, bounded output and the
deadline kill are decided once, and a query differs only by `--readonly`, its
5-second deadline and its `bd board query timed out` message.

[[crates/scribe-server/src/beads_board.rs#known_failure]] decides the typed
outcomes of a failed query ("not a Beads project", "issue vanished") from
everything that reader reads and more: all of stderr as one text, then every
envelope message on either stream, not only the one line chosen for display.
It used to read stderr, or else a bare `{"error": …}` alone on stdout, so the
schema-1 envelope the server asks for was always a generic failure. A missing
issue is `issue` with `not found`, or bd's resolver wording `no issue found
matching`. What `bd show` prints for an unknown id has not been captured from
a real bd; the fixture for that path is still hand-written.

### Generation fence and fan-out

Only a committed generation may replace the board cache or reach another authorized workspace on its project root.

Desktop board, issue detail and graph replies carry a region id but no project id. [[crates/scribe-server/src/ipc_server.rs#send_project_read]] checks that the window and region still show the requested root at enqueue time, including for the connection that started a refresh. An admitted write remains pinned to its original project and still returns its correlated result.

An applied write increments the process-local generation for that canonical
root while the write lock is held; the counter is not a Beads revision. The
server sends its correlated result first, then
[[crates/scribe-server/src/beads_board.rs#BeadsBoardCache#refresh_after_write]]
loads the authoritative board while retaining the file lock. Only after the
refresh settles does it release the lock and fan the board out.
[[crates/scribe-server/src/beads_board.rs#apply_refresh_if_current]] rejects a
load whose generation is already stale.

[[crates/scribe-server/src/ipc_server.rs#push_beads_board_for_root]] sends the
accepted snapshot to every authorized local `SingleController` workspace on
the same canonical root. Other roots and shared or remote participants receive
nothing. One structured completion log records root, issue, verb, generation,
outcome, and elapsed milliseconds. The executor and fan-out proofs live under
[[test#Test Harness#E2E Functional Tests#Real Beads Board Refresh#Server Beads Issue Writes]].

## Handoff

Zero-downtime server upgrades are implemented in  using Unix file descriptor passing.

### Protocol

The new server (with `--upgrade`) connects to the old server's handoff socket, sends `SCRIBE_UPGRADE` magic bytes, and receives serialized state plus PTY master fds via SCM_RIGHTS.

On Linux and macOS, the old server also verifies that the peer PID is a permitted Scribe server executable running with `--upgrade` before sending state or PTY fds. This prevents arbitrary same-UID clients from speaking the raw handoff protocol.

An ACK confirms receipt. If the ACK is not received (version mismatch, peer crash), the old server logs the failure and loops back to accept the next connection — it keeps serving until a compatible upgrade succeeds or `postinst` cold-restarts it. The handoff version is tracked to detect incompatible format changes. After the ACK, restoration, and session activation succeed, the new server emits `"IPC server listening"` immediately before its accept loop starts. The socket itself was already bound before the ACK (see [[server#Server#Handoff#Socket Takeover]]), so clients queue in its backlog during restoration. The upgraded server's durable tracing lives in the state-dir `server.log` (see [[server#Server#Startup#Upgrade Path]]).

The commit also authorises predecessor retirement. Debian `postinst` stops the old
service main process under `KillMode=process`, waits for every exact PID/start
identity captured before installation, then escalates TERM to KILL for an older
detached server wedged in runtime teardown. These signals never target the
successor or handed-off PTY children. Retirement (`retire_predecessor`) runs
once per upgrade: when the successor is ready, or earlier, while the installer
is still waiting, once the successor has sat at `committed` for
`HOT_RELOAD_PREDECESSOR_GRACE_SECS` (15 s) with a captured predecessor still
alive. Such a successor is blocked on the predecessor's singleton lock, and
only retiring the predecessor frees it; waiting out the restore timeout first
froze every terminal for five minutes. The unit stop is queued with
`--no-block`, because a wedged predecessor ignores systemd's SIGTERM and a
blocking stop sat out the unit's stop timeout. `committing` never authorises
retirement.

### Installer status file

An `--upgrade` server tells its installer how far the takeover got through `upgrade-status` in the runtime dir, written by [[crates/scribe-server/src/updater/post_upgrade.rs#write_upgrade_status]] as one `<phase> <pid>` line replaced by rename.

Only partial readiness appends ` partial <restored>/<offered>`, preserving the first two fields for older watchdogs.

[[crates/scribe-server/src/handoff.rs#acknowledge_handoff]] requires [[crates/scribe-server/src/updater/post_upgrade.rs#InstallerStatus]] to publish `committing` before replacing the IPC socket or sending the ACK. The receiver checks for a disconnected sender before staging, again under the publication lock immediately before writing the marker, and once more before replacing the socket. If the marker write or rename fails, the receiver abandons its staged listener without sending any ACK bytes. Only a full ACK advances the status to `committed`, before the blocking wait for the singleton lock. `committing` means "do not signal me": nobody outside the process can tell whether the ACK has left, and once it has the old server exits and this process is the only owner of every PTY. `committed` means the old server may be retired. A failed ACK leaves `committing` behind and the process exits on the error. `ready` is published by [[crates/scribe-server/src/updater/post_upgrade.rs#InstallerStatus#serving]] beside the `"IPC server listening"` line, and only by a process that acknowledged a handoff. After the ACK, failures to publish `committed` or `ready` are logged and cannot abort the takeover.

Debian `postinst` (`spawn_upgrade_server`, `upgrade_successor_phase`) removes any leftover file before spawning and ignores a file whose PID is not the successor it spawned. It captures the new PID's start time from `/proc/PID/stat` (field 22), then checks that identity and the state (field 3) after reading either readiness source and again after predecessor retirement. A vanished, reused, dead or zombie PID cannot report success. Unverifiable identity authorises neither a signal nor success. A launch that returned no PID left no successor, so it takes the failed-handoff path. The outcomes are:

- **Not committing** within `HOT_RELOAD_READY_TIMEOUT_SECS` (30 s), or dead: the old server still serves, so the successor is stopped and the consented cold-restart path decides. `stop_uncommitted_upgrade_server` is the only place a successor is signalled. Every signal goes through `signal_upgrade_successor`, which checks the captured identity right before sending: the PID can go to another process while the log is read or the freeze is awaited. It reads the log and then the status file (builtins only), sends SIGSTOP, waits until every thread shows as stopped in `/proc`, and reads the status file again: a frozen process without a marker has not sent its ACK and gets SIGKILL, one with a marker gets SIGCONT and is left alone. The earlier look-then-SIGTERM left about 20 ms in which a commit could land and the committed successor was still killed.
- **Committed but not ready** after a further `HOT_RELOAD_RESTORE_TIMEOUT_SECS` (300 s): the successor is never signalled and never cold-restarted over. If the predecessor was not retired during the wait it is retired now, and readiness is awaited once more for `HOT_RELOAD_READY_TIMEOUT_SECS`, which turns a successor that was only waiting on the predecessor into the ready outcome. Otherwise the runtime generation is recorded, no client is relaunched, and the install reports a degraded upgrade with the successor's PID and log path. A successor that the stop refused to signal, because its handoff began at the end of the first window, gets this same wait rather than being reported at once.
- **Committing and no further** after both waits: nothing is signalled, retired or cold-restarted, because the successor may still finish. The predecessor usually gave up on the ACK and still serves. If the in-app updater left its defer flag, `postinst` swaps it for `update-takeover-unconfirmed`, so the updater does not report a finished update ([[server#Server#Updater#Install Flow]]).
- **Ready**: the predecessor is retired and changed clients are relaunched. [[crates/scribe-server/src/main.rs#run_upgrade_receiver]] compares the offered sessions with the manager's admitted IDs before PTY activation. A partial restore still serves those sessions and never triggers a cold restart. The update itself did complete, so clients still get the normal completion announcement, which clears the progress label the predecessor left behind and says nothing about sessions. The counts go out in the status file and the fallback `IPC server listening; partial restore <restored>/<offered>` line. The installer warns with those counts instead of claiming success.

Every committed outcome, and a cold restart, also removes `update-defer-cold-restart`. The in-app updater that leaves it is the old server, which exits on the ACK before `dpkg` returns and so never got to remove it itself; left behind, it made a later terminal install defer a failed handoff to an update prompt nobody was showing.

The previous watchdog treated "readiness log line not seen in 30 s" as failure and sent SIGTERM to the successor before it had a handler, which closed every session whenever restoration was slow or `RUST_LOG` filtered the `info` line. The log lines remain as a fallback for a server that left no status file: `"IPC server listening"` reads as ready and `"handoff received"`, which is logged after the ACK, reads as committed.

dpkg always runs the new package's `postinst` against the new package's binary, so status-file and log-grep installers never meet the other generation's server in a normal upgrade or downgrade. The fallback covers hand-assembled packages, a locally replaced binary, and status writes that fail after the ACK.

#### Launch origin compatibility

Handoff appends optional `ai_launch_origin` after existing fields. Production sends named maps only; old omitted metadata decodes as unknown and known true/false survives restoration independently of provider hints.

[[crates/scribe-server/src/ipc_server.rs#serialize_live_for_handoff]] exports the live value and [[crates/scribe-server/src/session_manager.rs#restored_managed_session]] restores it unchanged. Image-state omission and existing image/Pi version gates are unchanged. Lower-level legacy positional decoding remains best-effort, including an omitted trailing image slot; pre-v6 transport is still rejected. Direct positional serialization of the current struct is not a supported writer: optional image omission can shift later fields. Named maps are the operational compatibility guarantee.

### Sender Bounds

The sender's listener and exchange run inline on the server's main task, so each step is bounded and only an acknowledged handoff ends the server loop. A refused attempt or a broken listener leaves the server serving.

The listen socket is non-blocking, so [[crates/scribe-server/src/handoff.rs#accept_handoff_peer]] yields between peers. A blocking listener never reports `WouldBlock`, which left the reactor's cached readiness set and parked the main thread in `accept(2)` after any failed attempt, starving the IPC accept loop and both shutdown signals until the next peer connected. An accept error that may clear (`EMFILE`, an aborted connection) is retried after a pause.

[[crates/scribe-server/src/handoff.rs#run_handoff_listener]] resolves only for an acknowledged handoff. A listener that cannot be set up or fails for good is logged and parked by [[crates/scribe-server/src/handoff.rs#until_handoff_completes]]: the server keeps its sessions and serves without hot upgrade until it restarts. Treating that error as completion made the server defuse every PTY and exit 0 with no successor.

The accepted peer is forced into blocking mode with socket timeouts, and [[crates/scribe-server/src/handoff.rs#bounded_io]] retries `EINTR` and timeout wake-ups up to a per-step deadline: 5 s for the upgrade request, 30 s for the whole state-and-fds send, 30 s for the ACK. Each attempt arms the socket timeout with what is left of its step, so a retry late in a step cannot stretch it past the deadline. The ACK bound matches the Debian watchdog on purpose. [[crates/scribe-server/src/handoff.rs#send_all]] loops over short writes, which a signal or a send timeout can produce; an unchecked short write left both ends waiting forever.

Giving up on the ACK must not leave two owners or a stranded socket, because the receiver renames its listener over the IPC socket path just before it ACKs, and a successful `send` alone cannot prove that the sender read it. When the exchange fails, [[crates/scribe-server/src/handoff.rs#close_peer_unless_acknowledged]] looks once for an ACK that already arrived, which completes the handoff, and otherwise closes the peer socket. The close is what refuses a later ACK on every platform, and it happens before the failed attempt resumes its readers: [[crates/scribe-server/src/handoff.rs#hand_off_to_peer]] takes the socket by value for that reason. On Linux a shutdown comes between the look and the close; it makes the peer's `send` fail at once and leaves already queued bytes readable, so a second look closes the gap entirely. macOS has no such step, because a `send` after the peer's shutdown still succeeds there and its bytes are dropped, so an ACK landing in the two system calls between the look and the close is accepted and lost. The receiver checks [[crates/scribe-server/src/handoff.rs#sender_hung_up]] before renaming. If the deadline falls after this check, the sender can still cancel or undo the publication (see [[server#Server#Handoff#Socket Takeover]]).

A shutdown signal cannot win the server loop's select once the payload is on the wire. [[crates/scribe-server/src/handoff.rs#exchange_with_peer]] is synchronous, so from the first payload byte to the outcome there is no suspension point, and a signal that interrupts a blocked call is retried instead of abandoning a receiver that is about to take over. Otherwise the old server could hang up children the successor already owns.

### Socket Takeover

The receiver claims the IPC socket path before it sends the ACK, because the ACK is what tells the old server to exit.

After the last SCM_RIGHTS receive, [[crates/scribe-server/src/handoff.rs#receive_handoff]] gets the bound listener back from [[crates/scribe-server/src/handoff.rs#acknowledge_handoff]]. Claiming it later — after the successor has rebuilt its sessions — left the path naming an exited server for the whole restore, which is proportional to session count. The client polls a lost connection every 100 ms and cold-starts a stateless server through systemd on the first refusal ([[client#Client#GPUI Client Spike#Server Lifecycle Wiring]]), so a large enough session set turned every hot reload into a guaranteed total loss: the cold server won the socket and the successor died with `EADDRINUSE`, holding the only PTY master fds.

Before sending state, [[crates/scribe-server/src/handoff.rs#hand_off_with_socket]] preserves the listening socket under a hard link in the private runtime directory. The receiver joins that link only if it names the same inode, or creates it itself for an older sender. If the filesystem cannot preserve the listener, the attempt fails before publication.

[[crates/scribe-server/src/handoff.rs#lock_socket_publication]] takes a nonblocking exclusive lock on `server.sock.upgrade.lock` before staging and holds it through `committed` or rollback. Another receiver fails without touching the marker or socket, even if a legacy sender has already admitted it. The lock file stays in place so contenders always lock the same inode. The sender never takes this lock: it must still be able to undo a stopped receiver’s rename.

[[crates/scribe-server/src/ipc_server.rs#acquire_server_socket]] stages the replacement on a sibling path. After the `committing` marker and the final peer check, [[crates/scribe-server/src/ipc_server.rs#SocketTakeover]] renames that listener over the live socket. Both publication and rollback use atomic rename, never unlink followed by bind. The staging and rollback names include the receiver PID so a late receiver cannot consume a subsequent attempt’s files.

The receiver opens `server.lock` before acknowledging. After sending its ACK, [[crates/scribe-server/src/handoff.rs#wait_for_handoff_lock]] checks the live socket against the staged listener’s device and inode while contending for the singleton lock and again under that lock, before restoring sessions or accepting clients. A rollback (including an ACK lost at close on macOS) or a newer publication makes the receiver discard its duplicate masters without starting readers. A slow lock release alone never aborts an acknowledged takeover. No new wire messages are required. A legacy sender without rollback never restores its socket, so a receiver cannot detect an ACK such a sender lost and keeps waiting for the lock.

Both platforms reach this path. Debian `postinst` spawns the receiver directly. On macOS, launchd starts the inactive managed slot with `--upgrade`; both jobs overlap through ACK, then the old slot exits successfully and stays inactive under `KeepAlive.SuccessfulExit = false`.

On a failed send the receiver restores the original listener, including against an older sender. It skips rollback if the live socket’s device and inode show that a peer without the lock has already replaced it. A failed restoration rename retains the recovery link for the other peer to retry. On a refused or timed-out ACK the sender independently rolls back: remove the staging name first, then rename the link back over the live path. Either the pending rename loses its source or the replacement is already published and is undone, even if the receiver died or is still stopped. A queued ACK accepted at the deadline commits instead. The sender also clears the fixed `server.sock.upgrade` staging name used by older receivers. The wire is unchanged; a predecessor built without rollback cannot itself recover a successor killed or stopped after publication.

One downgrade corner stays open. A receiver built before these checks looks at nothing before it renames. If it stalls between taking the descriptors and staging its socket, and wakes after this server gave up on it, it publishes a listener, fails its ACK and exits, and the path names a dead socket. Existing connections and sessions live on, but new clients cannot connect. That package's own `postinst` closes the usual case: it sends the receiver SIGTERM 30 s after spawning it, no later than the ACK bound, and the receiver installs no handler until it serves. A receiver started by hand has no such watchdog. Occupying the fixed staging name would refuse it, but would also refuse the next legitimate downgrade for as long as the stalled process lived, and past the death of this server, so there is no fence.

### Creates during a handoff

A `CreateSession` is refused while a handoff runs, with "Scribe is upgrading. Try again in a moment.", so every session is either in the payload or refused.

A handoff lists its sessions once. A create that registered after that was in nobody's list: the old server defused and exited, and the shell died with it. [[crates/scribe-server/src/ipc_server.rs#create_refusal]] therefore reads the handoff latch under the live-session write guard, just before the session is inserted. [[crates/scribe-server/src/handoff.rs#hand_off_to_peer]] raises the latch before it first reads that registry, so a create that saw it down is in the list. The latch is the transfer gate's own, read without the gate ([[crates/scribe-server/src/workspace_transfer.rs#TransferState#handoff_latch]]), because the gate comes before every registry guard and is held for the whole capture. A failed handoff lowers it. [[crates/scribe-server/src/ipc_server.rs#handle_create_session]] also asks before it starts a shell.

### State Transfer

The HandoffState contains per-session metadata, per-session replay payload, and workspace layout state for restart handoff.

Per-session payloads include independent optional window and icon titles, shell basename, remote context, provider task label, CWD, AI state (including optional provider conversation IDs used for resume behavior), and a  carrying the zstd-compressed ANSI replay for the session's visible grid plus scrollback. Missing native titles remain `None` across takeover instead of becoming a literal fallback title. File descriptors are transferred one-for-one with the serialized session list.

The optional `cwd_reported` flag distinguishes a reported directory from an unconfirmed launch or subscribe-time probe. When an older sender omits the flag, the successor preserves any known path; a missing path remains eligible for a probe.

Each session also carries an additive `#[serde(default)]` prompt-history payload, so a server upgrade leaves every AI pane's prompt bar standing; see [[server#Server#Sessions#Retained Prompt History]]. A sender that predates the field just means the first prompt after the upgrade rebuilds the history.

Each session carries additive `#[serde(default)]` environment window and envelope identities. The successor uses them for later persistence cleanup; older payloads omit them and retain the previous workspace-membership window fallback with no envelope id.

Each session also carries an additive `#[serde(default)]` image-state payload — the committed scene as a bounded replay burst, the framer's paused control-string prefix, and any chunked transfer still accumulating — so a hot reload does not blank a session's images; see [[terminal-images#Terminal Images#Image State Across Handoff]].

Each session also carries the child's PID and an additive `#[serde(default)]` child-identity token, so the receiver can prove the PID still names that child before hanging it up (see ). A sender that predates the field leaves it absent and the receiver treats the child as unproven.

Per-workspace payloads include name, accent color, split direction, session list, and project root path. The project root is an additive `#[serde(default)]` field so handoff from older servers defaults to `None`.

The per-window workspace tree rides separately in  and carries the per-leaf `active_tab_index` (also `#[serde(default)]` for cross-version compatibility — a pre-active-tab-aware sender degrades to 0, and the next client report restores the correct value). This is why focused-tab state survives `--upgrade` without a dedicated per-window state struct.

#### Membership self-healing

After rebuilding its maps from the handoff payload, [[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#restore_from_handoff]] re-files every restored session those maps lost, using the workspace id the session's own record carries.

The maps and the per-session records are separate truths, and only the maps rot: membership lost in one server generation (historically to a stale client's destructive closes) used to survive every later handoff, because restore trusted the maps alone — an unmapped session appears in no window's `SessionList` and is unreachable forever even though its shell keeps running. Healing re-adds the membership, auto-creates a workspace the maps lost entirely, and assigns windowless sessions to a sibling's window or the busiest restored window, so orphans resurface as ordinary tabs the user can re-file instead of leaking invisibly.

During partial local recovery, the adopting window's [[crates/scribe-server/src/workspace_manager.rs#HandoffWindowState]] carries `recovering_orphans`. A second handoff keeps those unclaimed tabs local-only until attached instead of assigning them to a potentially shared window. Older named payloads omit the flag and retain the original repair behavior.

### Session Replay Encoding

Both server-to-server hot-reload handoff and server-to-client reattach use the same primitive: a zstd-compressed ANSI replay that receivers feed through VTE to rebuild the `Term` durably.

The unified format replaces the legacy per-cell `ScreenSnapshot` on the reattach wire, shrinking attach payloads by 20-100x and eliminating the duplicate snapshot → ANSI round-trip the old two-format split produced.

Producers call , which snapshots the `Term` via  (reading the application's DEC private modes from `term.mode()` into the snapshot's `active_dec_modes: Vec<DecPrivateMode>` list), runs  to emit RIS followed by the target screen, mode-restoring DECSET sequences, scrollback, visible grid, and cursor, then zstd-compresses the result. Consumers feed the bytes through `vte::ansi::Processor::advance`, so one self-resetting stream replaces dirty or fresh terminal state and every subsequent attach sees the restored content.

RIS resets both screen buffers, history, margins, modes, attributes, and cursor before reconstruction. The encoder emits no ED 2: Alacritty implements it by scrolling one blank row into history even on a fresh grid. Receivers still normalize to the declared `scrollback_rows` after feed for N-1 payloads produced by a pre-RIS server; the client also conditionally prefixes RIS when decoding that old form.

Alt-screen sessions carry only the visible grid in the replay; alt-grid history is a resize artifact rather than user content, and alt-screen applications (vim, Claude Code) redraw their own UI on reconnect.

[[crates/scribe-common/src/screen_replay.rs#decompress_session_replay|Decoding streams]] the zstd frame in 64 KiB chunks and stops the moment the inflated stream would cross [[crates/scribe-common/src/screen_replay.rs#MAX_REPLAY_INFLATED_BYTES|an absolute 64 MiB ceiling]]. The earlier decoder sized a single flat buffer at eight bytes per declared cell, which the encoder overshoots by 4-5x on a truecolor-dense screen — every cell forcing its own SGR run costs 30+ bytes — so those sessions failed to decode and arrived blank. Nothing about the bound now comes from `cols`, `rows`, or `scrollback_rows`: an untrusted sender sets those independently of the bytes it actually ships, so only the observed encoded length seeds the initial allocation and only the ceiling stops the stream.

Two further limits keep the streamed decode from becoming its own denial-of-service lever, which the old one-shot bulk decode did not need. The output buffer starts at 8x the encoded length, floored at 64 KiB and capped at 4 MiB, and grows only as bytes arrive, so a small frame can never reserve the ceiling up front. The decoder also refuses a frame whose header declares a back-reference window past 8 MiB (window log 23): streaming decode allocates the declared window before producing output, and the encoder's level 3 never exceeds a window log of 21. Raising the compression level past a window log of 23 therefore needs an N/N-1 release window, since receivers on the old cap would reject the new encoder's frames.

A truncated or corrupt frame is an error rather than a short read, so a partial ANSI stream is never replayed into a `Term` — a garbled grid would be worse than the blank one this fix removes.

### Reader Pause

The sender parks every PTY reader before it snapshots, so no output is read by the old server after the state the successor restores from. The pause is reversible: a failed handoff resumes the readers.

The fds passed over SCM_RIGHTS share one open file description with the ones the old process keeps, so a byte the old reader consumes after its session's snapshot never reaches the successor's `Term`. [[crates/scribe-server/src/handoff.rs#hand_off_to_peer]] therefore calls [[crates/scribe-server/src/ipc_server.rs#pause_pty_readers_for_handoff]] after latching the transfer refusal and before [[crates/scribe-server/src/handoff.rs#serialize_state]]. Each session's [[crates/scribe-server/src/session_exit.rs#SessionExitGate|exit gate]] carries the pause request beside its cancel signal. The reader checks it ahead of every read, and its select races it against the read, so a parked reader has finished its last chunk, acknowledged, and issues no further `read()`. Output written meanwhile waits in the kernel PTY buffer for whichever server reads next.

A reader does not park the instant it is asked, because everything this process has read must be in the `Term` the handoff snapshots. [[crates/scribe-server/src/ipc_server.rs#settle_then_park]] first keeps reading while output is still arriving and stops at the first 5 ms gap (at most 100 ms in total): the kernel hands output over in pieces, so a chunk can end inside a UTF-8 character or an escape sequence, and neither the text parser's partial state nor a PTY filter's held prefix crosses a handoff. A gap between a program's writes is a boundary between sequences. It then flushes a synchronized update (DEC 2026) the ANSI processor is still buffering, through the same [[crates/scribe-server/src/ipc_server.rs#flush_pending_sync_update]] the 150 ms sync timeout uses; a parked reader never reaches that timeout, and the buffer can hold megabytes of consumed output. A title in those bytes is recorded before the reader acknowledges, so the snapshot carries it, and the answers to queries in them get what is left of the settle. The successor draws the rest of the frame as it arrives. Having parked spends the settle: a reader settles again only after it has itself seen the pause lifted, because a second handoff attempt may accept the acknowledgement the first one left up, and anything read after that would miss the snapshot.

A reader parks between sequences, not merely between reads. The parser's partial state does not cross a handoff, so a reader that stopped inside an escape sequence left its successor the tail of it, and a fresh parser draws that as text: the last bytes of an `ESC[?2026l` showing up in a pane as `026l`. A gap between writes is nearly always a boundary, but output that never pauses runs the settle out of time wherever the last read ended. The reader follows what it reads with a [[crates/scribe-pty/src/sequence_boundary.rs#SequenceBoundary]], and when the settle ends with a sequence or a multi-byte character open, [[crates/scribe-server/src/ipc_server.rs#read_to_sequence_boundary]] reads on to the end of it and no further.

That read takes one byte at a time, because a read cannot be taken back and everything after the sequence is the successor's. The bytes go through the ordinary loop as one chunk, so the acknowledgement still follows the last byte applied. A program in the middle of a write has the rest of its sequence in the kernel already, so this normally costs a few bytes and no waiting. It happens once per pause and is bounded at 4096 bytes and 50 ms in all, far inside the reader-pause bound. Inside a large image payload, or a string its program never ends, the reader gives up, logs at debug and parks where it is, as every such park did before. A reader that already acknowledged, or that the handoff stopped waiting for, skips it with the rest of the settle. Being between sequences says nothing about what the program is drawing: a reader inside an open synchronized update is where it should be, since the flush above applies the buffered bytes and the end marker reaches the successor whole.

A filter prefix that still has not completed is left held rather than flushed. Flushing would send the `Term` and every client half an escape sequence, and after a failed handoff it would let through the sequence the filter exists to drop. The reader reads on until the filter has let go instead ([[crates/scribe-server/src/ipc_server.rs#stopped_mid_stream]]). For the ED 3 filter that needs nothing extra: the boundary is followed over the raw bytes, ahead of the filters, and what that filter withholds is the start of one control sequence, so it counts as an open sequence. The LF filter withholds nothing.

The Claude picker filter is the exception, because its 18-byte signature is five whole sequences. After its `❯`, after either of its control sequences and after its `…`, the stream is between sequences while the filter holds three to fifteen bytes that are in neither the `Term` nor the kernel. The reader therefore asks that filter as well, and takes one more sequence at a time, within the same bounds, until the filter has either dropped the signature or passed the bytes on. If the rest does not arrive within the bounds the reader parks with the bytes still held: a failed handoff resumes and nothing is lost, and a committed one loses them, so the pane is missing those few characters until the program redraws.

[[crates/scribe-server/src/ipc_server.rs#serialize_paused_live_for_handoff]] captures IDs and gates together. It releases the registry while [[crates/scribe-server/src/session_exit.rs#ReaderPause#cover]] parks any reader the first pause missed. Creates are refused by then ([[server#Server#Handoff#Creates during a handoff]]), so this is a backstop. Only then does it stage surviving captured sessions, including any title, directory or resume report consumed during settlement. A session created after the ID capture is in neither set.

The wait for acknowledgements is bounded by [[crates/scribe-server/src/ipc_server.rs#READER_PAUSE_TIMEOUT]]. A reader wedged in an inline await cannot acknowledge; the handoff then snapshots anyway, and that one session may lose the output it reads after its snapshot. The wait marks each gate it gave up on. A marked reader skips the settle and parks after its current chunk. Even an already waiting [[crates/scribe-server/src/ipc_server.rs#select_pty_read_or_clipboard]] prioritizes cancellation and pause over ready PTY reads and replies.

[[crates/scribe-server/src/session_exit.rs#ReaderPause]] resumes every reader when dropped, which covers each failed attempt (refused version, serialization or transfer error, missing ACK) and a cancelled handoff future. Only the successor's ACK commits it. Committed readers stay parked until the process exits and never enter the exit funnel, so no `SessionExited` is published for a session that moved. Cancellation still wins over a pause, so a close or shutdown during one stops the reader normally.

The acknowledgement covers writes too: a parked reader neither reads nor writes its PTY until it is resumed. Once the successor acknowledges, the session is its to type into, and a terminal-query [[server#Sessions#Reader replies|answer]] arriving late from this process would land inside that input. So a reader writes the answers it still owes during the settle and no later. Once output has gone quiet they get what is left of the 100 ms, with nothing more read, so a program that is not reading its input cannot hold the park up. A reader that had already acknowledged, or that the handoff stopped waiting for, writes nothing on its way to the park. Being given up on also wakes a reader that is already inside its settle ([[crates/scribe-server/src/session_exit.rs#SessionExitGate#pause_wait_abandoned]]), which then parks at once, ahead of a read or a write that became possible at the same moment.

Whatever has not gone out stays queued and untouched while the reader is parked. A failed handoff resumes the reader and it writes them. A committed one loses them with the old process. The payload carries no pending answers and never did: before the queue an answer was written inside the reader's own chunk or cut off by the exit. A program can therefore be left waiting for the answer to a query it sent in the last moment before an upgrade. Before it acknowledges, the reader also gives up a write that has not put a byte on the PTY ([[crates/scribe-server/src/ipc_server/pty_replies.rs#PtyReplies#hold]]), so it does not sit on the PTY writer and keystrokes still reach the program during the pause. Only an answer the PTY took part of keeps the writer until a resume, so that nothing can land inside it.

The child-exit watcher's drain grace does not run while a pause is in force ([[crates/scribe-server/src/ipc_server.rs#wait_for_reader_drain]]). A parked reader drains nothing, so the 2 s grace would otherwise expire against it and a failed handoff would finalize the session with its last output unread. On a committed handoff the pause never lifts and the old server never finalizes the session: the successor reads the tail left in the PTY and reports the exit when its own reader reaches the end of the stream.

While the readers are parked no pane on the old server shows new output, and children that fill the kernel PTY buffer block on their writes. That lasts for the whole exchange: normally well under a second, but a receiver that stalls holds it until the send or ACK deadline gives up on it (30 s each, see [[server#Server#Handoff#Sender Bounds]]), after which the readers resume. Keystrokes still reach the children meanwhile; only their output waits.

That is the price of the pause, and it is paid on failed attempts too. A stalled or failing attempt freezes every pane's output, and holds back exit notifications for children that die meanwhile, for up to about twice the reader-pause bound plus the send and ACK deadlines (roughly 64 s) before this server recovers. Before the pause existed the panes kept streaming through a stalled attempt and only the main task was held.

The pause covers PTY bytes only. Resizes, hook events, and sessions created by a still-connected client after the snapshot are not held back, and the text parser's partial escape state does not travel (the reader parks between sequences for that reason; only a sequence longer than its align bounds is still split). The crash-recovery dump shares the collector but never pauses.

### Defuse Strategy

Before the old server exits, each session's [[crates/scribe-server/src/pty_guard.rs#PtyGuard|PtyGuard]] is [[crates/scribe-server/src/pty_guard.rs#PtyGuard#defuse|defused]], leaking the inner Pty through `ManuallyDrop` so its Drop impl never sends SIGHUP to the child.

Defuse is the guard's opposite of teardown: teardown exists to run `Pty::Drop` somewhere harmless, defuse exists to guarantee it never runs at all, so it consumes the guard inline rather than handing it to the blocking pool. The new server already holds the master fds via SCM_RIGHTS. Because defused sessions have `pty: None`, close handlers use  to send SIGHUP explicitly when those sessions are later destroyed.

That explicit SIGHUP aims at a bare PID rather than at a `Pty` the server owns, so it is gated on child identity. Handoff-inherited children reparent to init when the old server exits, which means init reaps them the instant they die and the PID can be handed to a stranger without this server ever noticing.

[[crates/scribe-server/src/child_identity.rs#read_child_identity|read_child_identity]] records a per-boot token for the child when it is spawned — the `starttime` field of `/proc/<pid>/stat` on Linux, the process start timestamp on macOS — and the token rides the handoff wire alongside `child_pid`. [[crates/scribe-server/src/ipc_server.rs#signal_if_handoff_session|signal_if_handoff_session]] re-reads it and compares before signalling. Anything short of a match logs and sends nothing: a recycled PID, a child that already exited, or a payload from a sender that predates the field. Those sessions still clean up through the reader's EOF path, which is the documented inherited-session exemption.

Reading the observed token at signal time narrows the reuse window to the gap between that read and the `kill` rather than closing it outright. Closing it outright would need a pidfd held since the fork, and inherited children never have one — the [[crates/scribe-server/src/child_watch.rs#open_child_pidfd|child-exit watcher]] deliberately leaves `child_pidfd` at `None` for them because a different process spawned them.

### Size Limits

Maximum handoff state size is 256 MiB, and one handoff carries at most 253 PTY file descriptors. Both sides verify peer UID, and Linux/macOS senders validate the peer process before sending sensitive state.

The sender passes every fd in a single `SCM_RIGHTS` message, which Linux caps at 253, so the session cap for creates is held at or below that ([[crates/scribe-server/src/handoff.rs#MAX_HANDOFF_FDS]]). The receiver separately bounds the declared fd count at 1024 as a sanity check on an untrusted number.

Restore is bounded by the live-session cap as well: [[crates/scribe-server/src/session_manager.rs#SessionManager#restore_from_handoff]] admits at most 256 sessions and logs the excess, so a corrupt or hostile payload cannot start the successor already over budget even though the receiver's fd count bound is four times higher.

Restore is also best-effort per session, because it runs after the ACK that tells the predecessor to exit: failing as a whole would discard every handed-off session. A session whose master fd cannot be duplicated or registered with the reactor is logged, its child is hung up through the identity-checked [[crates/scribe-server/src/child_identity.rs#hang_up_inherited_child]], and it is skipped; the rest are kept and the workspace tree is rebuilt from the surviving set. A partial restore logs the restored and offered counts at error level.

Typical v5 compressed payloads are in the low tens of megabytes even for many sessions at the default `scrollback_lines = 10_000`, since the ANSI replay + zstd combination is roughly 20-100x denser than the v4 per-cell MessagePack encoding.

Those are limits on the payload as it arrives. Inflation is bounded separately and per session: one replay may expand to at most [[crates/scribe-common/src/screen_replay.rs#MAX_REPLAY_INFLATED_BYTES|64 MiB]], matching [[crates/scribe-common/src/framing.rs#MAX_MESSAGE_SIZE|the IPC frame limit]] on the grounds that a replay too large to have crossed one frame has no legitimate consumer. The 256 MiB handoff figure caps the compressed state for the whole process, so it cannot serve as the per-session post-inflate bound.

### Version Bumps

Bump  when  changes incompatibly. Additive per-session fields that use `#[serde(default)]` stay on the current version because the wire format is named MessagePack: missing fields are filled with their defaults regardless of insertion position.

Feature 013 (remote window control) added no handoff fields — the remote listener is re-derived from config by the receiver rather than carried on the wire — so it stayed at v6; see .

A session's [[server#Server#Program Resume|Program Resume]] token and records are additive in the same way: an older receiver ignores them and simply stops believing that pane's reports.

The child-identity token added for the PID check is exactly such an additive field and also stays at v6: a receiver that has never heard of it decodes the payload and ignores the key, and a receiver that expects it fills the missing value with `None`.

Per-session terminal-image state is the one additive field that could not stay on the current version, because "the receiver ignores the key" is the failure: a pre-image server would restore every session's text with its images silently gone. An image-bearing pre-Pi payload declares v7; an image-free one still declares v6. See [[terminal-images#Terminal Images#Image State Across Handoff]].

`AiProvider::Pi` requires the same fail-safe treatment for a different reason: an older receiver cannot deserialize the new enum value. [[crates/scribe-server/src/handoff.rs#handoff_state_version]] declares v8 whenever any session's live state or provider hint names Pi, ahead of the image check. A v8 receiver accepts v6, v7, and v8 senders so both image-free and image-bearing forward upgrades remain hot; v6/v7 receivers refuse v8 before acknowledging, leaving the current server and its Pi session running instead of silently losing or misreading state. See [[test#Test Harness#Pi Provider Compatibility#Remote and handoff version gates]].

`AiState::WaitingForBackground` deliberately stays on v8. It only appears on Pi sessions, which already require a v8 receiver. An older v8 receiver fails to decode it in `read_state` before acknowledging, which is the same outcome as a version refusal: the current server keeps running. Forward upgrades are unaffected.

A nested rename is caught by committed bytes, not by review: [[test#Test Harness#Server handoff#Golden payloads still decode]] decodes one fixture per handoff version with the current types. Bumping the version means running that module's ignored generator once and adding the new file; existing fixtures are never regenerated, so a failing one means an older server's payload would no longer upgrade hot.

The sender uses `rmp_serde::to_vec_named` so `HandoffState` and `HandoffSession` serialize as MessagePack **maps** keyed by field name (since v6). Earlier versions used the default `rmp_serde::to_vec` which emitted MessagePack **arrays** — positional encoding where any field insertion in the middle of the struct silently mis-aligned every later field, breaking even "previous-version" hot-reloads despite `#[serde(default)]` annotations. Named encoding makes the invariant honest: as long as renames go through `#[serde(rename = "old_name")]` or `#[serde(alias = "old_name")]`, every additive struct change preserves backward compatibility. Cross-encoding handoff (v5 positional sender → v6 named receiver) is not supported; the old server remains active while the client asks for cold-restart approval.

Cold-restart is permitted only when hot-reload is genuinely impossible: incompatible state format (deserialization error — the underlying `rmp_serde` error is now propagated verbatim instead of being masked as "version mismatch"), version number outside the receiver's supported range, operational failure (OOM, fd/size limits, socket or zstd decode error, corrupted payload), or downgrade. A normal forward upgrade through any two consecutive releases that both use the named-map wire must hot-reload without terminating sessions.

On Linux that cold-restart path must also clean up any detached `scribe-server --upgrade` process left behind by the failed handoff before starting the user service again; otherwise the stale process can keep `server.sock` and `server.lock`, causing the restarted unit to fail with "another scribe-server is already running". On macOS, a failed handoff returns the old live connection with `CompletedRestartRequired`; only the helper started after user confirmation may unregister both jobs, terminate survivors, clear sockets, and register a fresh primary slot.

### Binary Change Detection

All three binaries (server, client, settings) use SHA-256 hash comparison to skip unnecessary restarts during upgrades, and Linux server upgrades also track a persisted runtime-generation stamp for launcher and service behavior changes.

On Linux, `postinst` compares each running binary (`/proc/PID/exe`) against the installed copy and also checks whether the desired `server-runtime-generation` differs from the stamp recorded in `/run/user/{uid}/{app}/server-runtime-generation`. That stamp is an opaque SHA-256 signature derived from the launch-critical `postinst` behavior plus the installed user service unit, so package installs hot-reload after launch-contract changes even when the server binary is byte-identical. `postinst` also refreshes service enablement so older `default.target` symlinks are removed and the service is enabled for `graphical-session.target`. Replacement processes inherit GUI session variables from `systemctl --user show-environment`, falling back to the invoking shell only when needed. Client relaunches wait for every previous PID to exit and skip relaunch if one survives, treating zombie tasks as exited; see [[server#Server#Updater#macOS Hot-Reload#Stopping clients for a relaunch]]. The Debian hot-reload watchdog gives a successor 30 seconds to take the sessions over and never stops one that has (see [[server#Server#Handoff#Installer status file]]). On macOS, the updater compares old (`.app.prev`) and new server binaries plus both bundled LaunchAgent definitions, treating hash failures as changed, then asks the replacement bundle's client to register the inactive LaunchAgent. A manually replaced DMG has no old-bundle hash comparison, so launchd readiness records the serving executable's device/inode identity; a newly launched client compares it with the installed server and uses the later modification/change timestamp only for legacy markers that predate that field.

## Crash Recovery Dump

The server checkpoints its live state to an encrypted file on a dirty-gated interval and at graceful shutdown, and loads it back on the next cold start, so a crash, SIGKILL, or ordinary service stop no longer loses every terminal's contents.

[[crates/scribe-server/src/state_dump.rs|state_dump]] persists the same [[crates/scribe-server/src/handoff.rs#HandoffState|HandoffState]] the hot handoff sends — sessions with their replay scrollback, metadata, and workspace trees — minus the PTY fds only a live SCM_RIGHTS transfer can carry, collected by the handoff's own [[crates/scribe-server/src/handoff.rs#collect_state|collect_state]]. Terminal contents are as sensitive as env values, so the dump takes the env store's at-rest posture: the MessagePack payload is AEAD-sealed via [[crates/scribe-server/src/env_store/envelope.rs#seal_bytes|seal_bytes]] with a dedicated DEK under the keystore's `state-dump-key` account ([[crates/scribe-server/src/env_store/keystore.rs#get_named_dek|get_named_dek]] / [[crates/scribe-server/src/env_store/keystore.rs#set_named_dek|set_named_dek]]), and keystore failure stops dumping rather than falling back to plaintext. The file lives under the flavor's state dir at `recovery/server-state.envz`, written 0600 in a 0700 dir via the env store's same-directory temp-file, fsync, atomic-rename pattern ([[crates/scribe-server/src/state_dump.rs#write_private_atomic|write_private_atomic]]). Serialized dumps above the handoff receiver's 256 MiB cap are skipped, so a dump can never persist what a handoff would refuse; a state with zero sessions removes the file instead, so stale ciphertext cannot outlive the sessions it described.

Dumping is dirty-gated, not periodic-unconditional: every state mutation worth persisting (any `Term` mutation, hook ingress, the session lifecycle funnels, and the workspace-manager mutators) bumps an atomic generation through [[crates/scribe-server/src/state_dump.rs#mark_dirty|mark_dirty]], and [[crates/scribe-server/src/state_dump.rs#spawn_dump_task|the dump task]] re-checkpoints on its 30 s tick ([[crates/scribe-server/src/state_dump.rs#DUMP_INTERVAL|DUMP_INTERVAL]]) only when the generation moved, sampling it before collection so a mutation landing mid-dump forces a re-dump rather than being lost. A checkpoint re-encodes only the sessions whose `Term` changed (see [[server#Server#Crash Recovery Dump#Dirty tracking and cadence]]). Ctrl+C and SIGTERM (systemd stop, launchd removal, reboot) both take the same dump-then-exit path via [[crates/scribe-server/src/state_dump.rs#dump_now|dump_now]]; a completed handoff deliberately writes no final dump, because the successor owns the sessions and a stale dump from the predecessor could only shadow a fresher one.

Recovery is content-only and self-gating. A cold start loads the dump through [[crates/scribe-server/src/state_dump.rs#load_recovered_sessions|load_recovered_sessions]] — bounded by a 2 s timeout so a wedged keystore cannot hold the accept loop hostage — into a map keyed by env-envelope id (the client's launch id); a handoff start uses an empty map because the handed-off sessions are alive. A cold-restart replay's `CreateSession` naming a recovered launch consumes its entry and [[crates/scribe-server/src/ipc_server.rs#inject_recovered_replay|inject_recovered_replay]] seeds the fresh Term with the pre-crash scrollback before the PTY reader task exists, so the shell's first byte lands after it by construction; a trailing epilogue leaves the alt screen, resets margins, mouse reporting, and SGR, and paints a dim separator line so the dead session's terminal state cannot leak into the fresh shell. The session then has its full replay marked dirty so the drain sends the seeded history to the client, ordered ahead of live output. Consuming the entry keeps a second replay of the same snapshot (a claim-TTL reclaim after a crash loop) from stacking the history twice. Workspace and window state in the dump is ignored on load — the client's replay re-reports the layout — so the dump cannot fight the client over topology, and a window the user killed replays nothing and never shows recovered content.

Every load failure degrades to an empty map: recovery is best-effort and a server must never refuse to start over it. [[crates/scribe-server/src/state_dump.rs#decode_dump|decode_dump]] gates the payload's declared version through the same [[crates/scribe-server/src/handoff.rs#handoff_version_accepted|handoff_version_accepted]] an upgrade receiver applies. A dump that fails that decode or gate is never recovered from, but it is kept rather than deleted (see [[server#Server#Crash Recovery Dump#A dump this build cannot use is kept, not deleted]]); one that does not open under this install's key is removed; an unreadable file or missing key is merely skipped. A successfully loaded file is left in place — the next dirty dump supersedes it, so a server that crashes again before its first dump still recovers the same content.

### Dump round-trips through the sealed envelope

A `HandoffState` sealed with the dump DEK decodes back with its version and sessions intact, and the recovered map keeps only sessions carrying both an envelope id and a replay — the id-less session has no key a cold-restart replay could present.

### Dump rejects foreign versions and keys

A dump declaring a future handoff version is refused exactly as an upgrade receiver would refuse it, and a dump sealed under a different DEK fails AEAD open — both degrade to no recovery rather than to garbage state.

### A dump this build cannot use is kept, not deleted

A dump whose payload does not decode, or whose version is refused, is moved to `server-state.rejected.envz` beside the live dump instead of being deleted. It is still never recovered from.

The dump decodes through the handoff's own types and version gate, so it is rejected exactly when a handoff between the same two builds fails: the upgrade falls back to a cold restart, the old server writes its final dump at SIGTERM, and the new server cannot read it. Deleting it erased the only record of what the old server tried to hand over. [[crates/scribe-server/src/state_dump.rs#set_aside_rejected_dump]] renames it, because the next dirty dump would overwrite it in place within one interval, and logs the decode error. The slot holds one file, stays sealed in the same 0700 directory, and [[crates/scribe-server/src/state_dump.rs#expire_rejected_dump]] removes it seven days after it was written. The check runs at a cold start and on every tick of the dump task, so a server that runs for weeks or is only ever upgraded hot keeps to the same retention. A dump that fails AEAD open holds nothing readable and is still removed.

### Sessions without a replay or launch id are dropped

Reducing a decoded dump to the per-launch replay map drops sessions missing a replay payload or an envelope id, keeping exactly the launches a cold-restart replay can name.

### Recovered scrollback seeds a fresh Term

Injecting a recovered replay into a not-yet-started session's Term puts the dead session's content on the fresh grid, with the dim "scrollback restored" marker trailing it where the fresh shell's prompt will follow.

The epilogue undoes the dead session's terminal state — alt screen exited, cursor re-shown, mouse reporting, SGR encoding, and focus events off — so none of it leaks into the fresh shell. An undecodable replay seeds nothing and leaves the session blank.

## Crash Recovery Dump

The server checkpoints its session and workspace state to disk so a crash, SIGKILL, or ordinary service stop no longer loses every terminal's contents — the next cold start hands each replayed pane its pre-crash scrollback.

Before this, the server's authoritative state lived only in RAM plus the `--upgrade` handoff socket: recovery after a dead server rode entirely on the client's own snapshots, which restore layout and relaunch commands but cannot restore what the terminals showed. [[crates/scribe-server/src/state_dump.rs]] closes that by reusing the handoff pipeline verbatim — [[crates/scribe-server/src/handoff.rs#collect_state]] collects the same `HandoffState` (per-session zstd ANSI replays, titles, CWDs, AI state, prompt history, env identities, workspace and window trees), the dump simply drops the fds only a live SCM_RIGHTS transfer can carry — so the on-disk dump and the handoff wire can never drift apart in what they capture.

### Dirty tracking and cadence

[[crates/scribe-server/src/state_dump.rs#spawn_dump_task]] samples a process-wide generation counter every [[crates/scribe-server/src/state_dump.rs#DUMP_INTERVAL|30 seconds]] and writes only when it moved, so an idle server costs nothing.

[[crates/scribe-server/src/state_dump.rs#mark_dirty]] is bumped by every `Term` mutation (through [[crates/scribe-server/src/ipc_server.rs#TermCommit]]), hook ingress (AI state and env events arrive off the byte path), the session lifecycle funnels (`start_session`, `finalize_session_exit`), and the [[crates/scribe-server/src/workspace_manager.rs|WorkspaceManager]] mutators (membership, moves, tree reports, window removal). The generation is sampled before collection, so a mutation landing mid-dump keeps the counter ahead and the next tick re-dumps. The loop initialises one behind the live generation, which is what makes a successor that restored handoff sessions write its first dump on the first tick. The MessagePack encode, the seal, and the file write run on the blocking pool ([[crates/scribe-server/src/state_dump.rs#encode_seal_and_write]]); the per-session snapshot and replay build run on the dump task.

A tick re-encodes only the sessions whose `Term` changed. The dump task owns a [[crates/scribe-server/src/state_dump.rs#ReplayCache]]: each session's last encoded replay and the `TermCommit` revision it was taken at, read under the same `Term` lock hold as the snapshot. While the revision stands still, [[crates/scribe-server/src/ipc_server.rs#capture_session_replay]] shares the cached replay and does not lock the `Term`. The goal is that an unchanged session costs a tick no `Term` lock and no encode; `cargo test -p scribe-server the_crash_dump_reuses` checks it ([[test#Test Harness#Server handoff#Crash dump re-encodes only changed sessions]]).

The revision moves with every mutation of a registered session's `Term`: PTY and image feeds, the injected mouse-mode reset, a synchronized-update flush, a scrollback trim, a resize, and a reloaded scrollback limit. A new path that mutates a `Term` must call `advance` or `note_mutation` under its lock, or a crash loses what it changed. Recovered or handed-off scrollback and the config notice are painted before the session has a cursor, so no cached replay can predate them. The revision is raised before the generation, and the task reads the generation first, so a tick can never mark a mutation as dumped while missing it.

Metadata and terminal images are read fresh every time. Images stay out of the cache because their byte ceiling is shared by the whole payload, a scene can change without the `Term`, recovery never reads them, and exporting 20 text-only sessions takes about 25 microseconds.

Measured with 20 sessions of log-like output at 200x50, one of them active, in a release build: collecting took 1.35 s per tick before and takes 65 ms now at the default 10,000 lines, and 13 to 20 s before against 0.7 s now at the 100,000-line maximum. The cache held 10 MB and 102 MB. Encoding, sealing and rewriting the whole file costs what it did, about 0.13 s and 1.3 s, and is now the larger part of a tick, off every `Term` lock.

The cache drops a session that left the registry at the next tick, and everything when the keystore yields no key. The key is read before any session is encoded, so a machine without a keystore no longer snapshots sessions it cannot save.

Graceful shutdown writes one final dump: the signal arm of [[crates/scribe-server/src/main.rs#run_server_loop]] runs [[crates/scribe-server/src/state_dump.rs#dump_now]] before `shutdown_pty_readers`, and the server now handles SIGTERM ([[crates/scribe-server/src/main.rs#wait_for_sigterm]]) alongside Ctrl+C — `systemctl stop`, launchd job removal, and reboot all deliver SIGTERM, so every ordinary service stop is content-preserving instead of a silent kill. This dump passes no cache and snapshots every session: it is the last copy, and no later tick could correct a stale replay in it. A handoff never uses the cache either; it snapshots every `Term` with the readers parked. The handoff exit path dumps nothing and aborts the task: the successor owns the sessions now and writes its own dumps, so a stale dump from the predecessor could only shadow a fresher one.

### Sealed at rest

Terminal contents are as sensitive as env values, so the dump takes the env store's exact at-rest posture: AEAD-sealed, DEK in the OS keystore, no plaintext fallback.

The named-MessagePack payload is sealed by [[crates/scribe-server/src/env_store/envelope.rs#seal_bytes]] (the raw-bytes generalisation of the env envelope format) under a dedicated flavor-scoped DEK filed at the fixed keystore account `state-dump-key` ([[crates/scribe-server/src/env_store/keystore.rs#get_named_dek]]); a keystore failure skips the dump rather than writing plaintext. The file lands at `<state_dir>/recovery/server-state.envz` through the same 0700-dir/0600-file write-temp-fsync-rename dance as the env store, and a serialized state above the handoff receiver's 256 MiB cap is refused, so a dump can never persist what a handoff would not accept. A state with zero sessions removes the file instead of writing an empty one — stale ciphertext should not outlive the sessions it described — but only once this process has itself dumped live sessions: a fresh idle server's zero-session state says nothing about its predecessor's dump, and deleting it on the first tick would destroy a crash's recovery file before any client replayed it.

### Load and injection

A cold start loads the dump into a map keyed by env-envelope id (the client's launch id), and a cold-restart `CreateSession` naming a recovered launch gets the dead session's scrollback fed into its fresh Term before the shell's first byte.

[[crates/scribe-server/src/state_dump.rs#load_recovered_sessions]] runs only on the normal (non-upgrade) startup path, bounded by a two-second timeout so a wedged keystore cannot hold the accept loop hostage — dialing clients queue in the already-bound listener's backlog either way, and a timeout just means blank replayed panes, exactly the pre-dump behavior. The payload's declared handoff version is gated through [[crates/scribe-server/src/handoff.rs#handoff_version_accepted]] exactly as an upgrade receiver would, so a dump written by an incompatible server is set aside for diagnosis, not misread. Only sessions carrying both an envelope id and a replay enter the map ([[crates/scribe-server/src/state_dump.rs#recovered_map_from_state]]); the dump's workspace and window state is deliberately ignored, because the client's replay re-reports the layout and a server-side copy could only fight it.

Recovery is self-gating: an entry is consumed only when a replay presents its launch id ([[crates/scribe-server/src/ipc_server.rs#seed_recovered_scrollback]]), so a window the user killed — whose snapshot is gone — replays nothing and its content is never shown, and the claim-TTL reclaim path cannot stack the same history twice in one server generation. [[crates/scribe-server/src/ipc_server.rs#inject_recovered_replay]] feeds the decompressed replay through the session's own ANSI processor before the reader task exists (the kernel buffers the shell's opening output until the first read, so ordering is by construction), then appends [[crates/scribe-server/src/ipc_server.rs#RECOVERED_SCROLLBACK_EPILOGUE]]: mouse/focus DECRSTs, cursor re-show, SGR reset, and a dim marker line separating history from the fresh shell. Alt-screen exit is prepended only when the replay says the dead session was in the alt screen, and there is no `CSI r`, because both sequences home the cursor as a side effect and would paint the marker over the restored content on a primary-screen replay. Because a fresh session streams from byte zero and never receives an attach replay, the create path marks the session replay-dirty on the creating connection ([[crates/scribe-server/src/ipc_server/output.rs#ClientSink#mark_session_replay_dirty]]), and the writer's existing resync machinery ships the seeded Term as one compressed `SessionReplay` behind `SessionCreated`. The replay is encoded at the dead session's grid; a replayed pane is recreated at its snapshot geometry so the dims normally match, and a mismatch wraps at the old width rather than dropping content.

### Dump round-trips through the sealed envelope

A `HandoffState` sealed with the dump DEK decodes back with its version and sessions intact, and reduces to a recovery map holding exactly the launch-id-keyed replay payloads.

### Dump rejects foreign versions and keys

A payload declaring a handoff version outside the receiver's accepted range is refused after decryption, and a payload sealed under a different DEK fails AEAD authentication outright.

### Sessions without a replay or launch id are dropped

Only sessions carrying both an env-envelope id and a replay payload enter the recovery map; an id-less session has no key a cold-restart replay could ever present, and a replay-less one has nothing to show.

### Recovered scrollback seeds a fresh Term

Injecting a recovered replay puts the dead session's content and the dim marker line on the fresh grid in order, and leaves the Term untouched when the frame is corrupt.

A session that died inside a full-screen app is cleaned up on the way in: the epilogue exits the alt screen, re-shows the hidden cursor, and turns off mouse and focus reporting, so none of the dead app's modes leak into the fresh shell.

## Updater

Background update checker in  that polls GitHub releases and installs verified updates with platform-specific strategies.

### Check Cycle

After a 30-second initial delay, the updater checks on a configurable interval (from `UpdateConfig.check_interval_secs`, minimum 300 seconds) via a single `fetch_latest_release()` call to the GitHub releases API.

Each applied `ConfigReloaded` hands the task the reloaded `[update]` table through [[crates/scribe-server/src/updater.rs#UpdaterHandle#reconfigure]]; equal settings are ignored, and turning polling on or changing the interval starts the schedule over as a fresh server would ([[crates/scribe-server/src/updater.rs#restarts_schedule]]).

Stable channel filters out drafts and prereleases; Beta channel includes prereleases. The endpoint can be overridden via the `SCRIBE_UPDATE_API_URL` environment variable for testing. On failure, one retry is attempted after a 5-second backoff before giving up until the next cycle. Dismissed versions remain suppressed until a newer version appears.

### Manual Check

`UpdaterHandle::request_check` runs an immediate check off the periodic schedule and returns the outcome via a per-call oneshot reply channel.

Unlike the periodic path, it overrides the dismissed-version filter so an explicit user click always re-broadcasts a still-current update; the dismissed tracker is then refreshed so the next periodic tick stays quiet. Manual checks work even when `update.enabled = false` — the updater task always runs and only the periodic interval branch is gated by the config flag, so a user with auto-checks turned off can still drive checks from the settings window's "Check Now" button.

The reply channel has capacity 1; concurrent requests fail-fast with `Failed { reason: "already in progress" }` rather than blocking the caller's connection budget. A 20-second internal timeout caps the wait if the select loop is busy installing an update, surfacing a clean "install in progress" message instead of a generic transport timeout.

The standalone settings window can also kick off an install on the same transient first-message path. `ClientMessage::TriggerUpdate` is accepted as a transient action alongside `CheckForUpdates` and `ListReleases` (no `Hello` required, no reply frame) and routes directly to `UpdaterHandle::trigger()`. The trigger channel is single-slot so duplicate requests from the settings window and an in-client overlay collapse safely; `UpdateProgress` is broadcast only to registered clients, so the in-client overlay continues to own the live download/verify/install feedback and the restart-required prompt.

### Install Flow

Downloads the platform-specific asset via streaming (no full buffering in memory) and fetches its minisig signature in parallel, then verifies with the embedded real minisign public key.

Verification and the install itself are synchronous, so [[crates/scribe-server/src/updater.rs#run_blocking_install_step]] runs each on the blocking pool while the updater task awaits it. The install waits on the polkit prompt and all of `dpkg` on Linux, or on the bundle swap and the handoff poll on macOS, and it spans the hot handoff this same process has to serve; run inline it parked a Tokio worker for the whole install, which on a single-worker host froze the runtime the handoff depends on. Awaiting the stage keeps installs one at a time, and the staging directory moves into the install stage so it still outlives the install.

Downloads are staged in a private per-update runtime directory with owner-only files, download byte caps, and request timeouts. Linux installs keep the verified package fd open, unlink the path, and pass `/proc/{pid}/fd/{fd}` to `pkexec dpkg` so the privileged install reads the verified inode rather than a mutable temp path.

On Linux, installation uses `pkexec dpkg -i`; the Debian maintainer scripts recover the invoking desktop UID from `SUDO_UID` or `PKEXEC_UID` so user services, runtime directories, and hook setup still target the logged-in user. Updater-triggered installs also create a runtime `update-defer-cold-restart` marker first, so `postinst` can report a handoff failure back to the UI with `update-restart-required` instead of immediately killing live sessions. A takeover that began and was never confirmed is reported with `update-takeover-unconfirmed` instead. [[crates/scribe-server/src/updater.rs#installed_outcome]] turns that into `Failed` with the reason. It is not `Completed`, because the old server still runs, and not a restart offer, because a cold restart would close every session. With neither flag the install succeeded, a server left running because its binary did not change included. The new flag has its own name because updaters that predate it treat `update-restart-required` as that offer; they ignore the new one and still report `Completed`. On macOS, it uses `hdiutil attach` + `ditto` and replaces the currently running `.app` bundle derived from `current_exe()` instead of assuming `/Applications/Scribe.app`. Progress is broadcast to all connected clients.

The mount-and-replace step lives in [[crates/scribe-server/src/updater/macos_install.rs#swap_bundle_from_dmg]], separated from the surrounding process orchestration so its ordering can be unit-tested on any platform (see [[test#Test Harness#macOS updater bundle swap]]). The DMG is attached read-only at a mount point the caller pins with `-mountpoint`, inside the same private staging directory that holds the verified asset. The mount point is never recovered by parsing `hdiutil` output: `-quiet` suppresses that output entirely, and even without it a second mount of the same volume name lands at `/Volumes/<name> 1`, which a whitespace-split misreads. Mounting outside `/Volumes` also keeps the volume out of the shared namespace, so a leaked mount from an earlier attempt cannot misdirect the copy.

### Rollback

Restores the previous installation if an update fails mid-install.

On macOS, the existing `.app` bundle is renamed to an adjacent `.app.prev` backup before `ditto` copies the new version. If `ditto` fails, that adjacent backup is renamed back to restore the previous version. A stale `.app.prev` from an earlier failed update is cleared first so the rename cannot collide with it. On Linux, rollback relies on dpkg's own transactional behavior.

The mount is released on every path out of the swap once the attach has succeeded, not only on the success path. An early return between attach and copy was what left a mounted volume behind when the mount-point parse failed, and the detach is now paired with the attach by construction.

A failed attach is cleaned up too. `hdiutil attach` can attach an image's devices and then fail at the mount step, leaving them with no mount point for a detach to target, so the failure path runs [[crates/scribe-server/src/updater/macos_install.rs#attached_devices_for]] over `hdiutil info -plist` and detaches the whole-disk node for that image. The same teardown is the fallback when detaching by mount point fails. Both are best-effort: unparsable output yields no devices, because a cleanup failure must never mask the install failure that triggered it.

### Completion Reporting

The server that performs a macOS update cannot report its own outcome, so the survivor does it — see [[test#Test Harness#Post-upgrade announcement]].

On a successful hot reload the old server exits inside `install_update` while the handoff completes, before `run_install` can broadcast `Completed`. A client is left on a stale progress label, and the staging directory is never dropped because `UpdateDownloadStage::drop` never runs. The `--upgrade` successor therefore calls [[crates/scribe-server/src/updater/post_upgrade.rs#record_upgrade]] at startup, reaps any orphaned `update-*` directories, and broadcasts `Completed` once a client reconnects. This is the rule every established updater follows: nginx lets the new master report while the old drains, and Sparkle and Squirrel let the relaunched app report for the installer that replaced it.

### Updates stay on the owning machine

Update state and the quit-everything request describe one machine's install, so neither crosses a remote connection in either direction.

[[crates/scribe-server/src/updater.rs#broadcast]] sends `UpdateAvailable` and `UpdateProgress` through [[crates/scribe-server/src/ipc_server.rs#connected_local_window_writers]], each window's owning-machine participant, and [[crates/scribe-server/src/updater.rs#announce_upgrade_completion]] waits for one of those rather than for any controller. [[crates/scribe-server/src/ipc_server/remote_policy.rs#remote_access]] classes `QuitAll`, `TriggerUpdate`, `DismissUpdate`, `CheckForUpdates`, `ListReleases` and `EnvPreflight` as local-only, so [[crates/scribe-server/src/ipc_server.rs#dispatch_message]] drops them on a remote connection. The last three are asked only by this machine's settings window, on a local socket, so a peer has no use for the host's update check, release list or keystore probe. `ConfigReloaded` is local-only too: it makes the server re-read its own config file, and the file a remote window saw change is on that window's machine. The GPUI client no longer sends it over a remote link ([[crates/scribe-client/src/main.rs#announce_config_reload]]); older clients still do. That function classifies every `ClientMessage` variant in one match with no wildcard arm, so a new variant does not compile until it is classed; the peer-list queries and `LanApprovalDecision` are refused to a peer the same way. A remote window also ignores update messages on its own side ([[crates/scribe-client/src/main.rs#on_update_message]]), because hosts through 0.3.3 still send them.

Before this, the broadcast went to each window's controller. A peer controlling a window saw the host's update offer with nothing naming the machine, could install it there, and on `CompletedRestartRequired` its "Continue" started the restart helper on the machine it sat at, cold-restarting the wrong server.

### macOS Hot-Reload

After a successful `ditto`, the updater activates the inactive launchd slot so the newly installed server starts with `--upgrade` and overlaps the predecessor.

The app carries two agents under `Contents/Library/LaunchAgents`, with relative `BundleProgram` paths and distinct primary/alternate labels. [[crates/scribe-common/src/macos_launchd.rs#activate_replacement]] follows Apple's update contract: it serializes registrars, accepts an already-running target only after its PID-validated marker and command line prove serving readiness, otherwise asynchronously unregisters the proven-inactive job, waits until Service Management confirms its process is gone, then registers the new bundle's definition. The Objective-C calls are isolated in a private adapter with an audited `unsafe_code` exception; the lifecycle state machine stays under the workspace-wide deny. The registrar remains serialized until the bootstrapped process acquires that slot lock, closing the duplicate-activation gap. Registration immediately bootstraps the LaunchAgent, so no `kickstart` or detached long-lived server is involved. Once serving, the successor launches the new bundle's one-shot client to wait for and unregister its predecessor, leaving only one login agent registered. The old updater invokes the same new-bundle client for activation, ensuring Service Management never resolves the moved-aside predecessor. Legacy `~/Library/LaunchAgents` entries migrate from either historical launchd domain only while inactive.

Both agents from [[crates/scribe-common/src/macos_launchd.rs#plist_contents]] declare `ProcessType` `Interactive`. launchd gives a job's process type to everything the job spawns, and every shell is a child of the server rather than of the GUI client, so `Background` throttled each tab's programs while the same programs ran at normal priority in Terminal.app. The type is fixed when a process is forked, so sessions that survive a warm handoff keep the type of the server that forked them until their shell is replaced. [[test#Test Harness#macOS launchd lifecycle#Bundled agents run the server unthrottled]] pins the value.

The active slot comes from its command line or PID-validated marker; an observed no-slot legacy command maps to primary, while unreadable process metadata fails closed. Only the other slot may activate. The updater snapshots the prior replacement owner, then waits 30 seconds for both ACK and a newly owned replacement-slot readiness marker, so stale marker content or socket disappearance alone cannot trigger client relaunch. A candidate that fails before ACK while the predecessor still serves exits successfully so launchd does not crash-loop; so does one that finds its ACK was lost and the predecessor's listener restored. Once it owns the handoff, any failure restarts into normal ownership because the successor's own renamed listener is not evidence that the predecessor survived. Registration failures fail the install without offering a cold restart; only a successfully started candidate that cannot take over produces `CompletedRestartRequired`.

When the client binary changed, the predecessor starts a one-shot relay from the replacement bundle before activating the server successor. The relay carries the old server PID plus each pre-install client's PID and process start time. It first calls `setsid`: launchd kills what remains of a job's process group when the job dies, the relay is a child of the predecessor, and the predecessor's job dies when its runtime finishes shutting down a few seconds after the handoff. It then waits until a different socket peer also owns the PID-validated serving marker, drops any tracked PID whose start time changed, and hands the rest to [[crates/scribe-client/src/server_lifecycle.rs#stop_tracked_clients]]. A clean exit launches exactly one replacement client. On macOS the relaunch asks LaunchServices (`open -n -a` on the bundle) instead of spawning the executable: the relay descends from the server's launchd job, and a spawned client would inherit that job's process type rather than run as an app. If `open` fails, the relay falls back to spawning it directly. A failed server handoff never reaches the shutdown phase.

#### Stopping clients for a relaunch

Every update path stops clients with SIGTERM sent by PID, because a PID is the one address that reaches every process the update tracks.

[[crates/scribe-client/src/server_lifecycle.rs#stop_tracked_clients]] serves both the macOS relay and the deferred restart helper, and the Debian `postinst` does the same in `stop_client_processes`. SIGTERM is the client's graceful-shutdown signal since 0.1.6, the release that introduced the relay: each hosted window flushes its restore state before the process exits, and a settings window has none to flush. A client that survives ten seconds blocks the relaunch. It is neither killed (except by `postinst`, which escalates to SIGKILL after the same ten seconds) nor joined by a second copy. [[server#Server#Updater#Update and restart policy by platform]] holds the three copies of this policy side by side.

Through 0.3.3 the relay instead sent a transient local `QuitAll` and waited for the server's `QuitRequested` broadcast. That broadcast reaches only windows registered with the local server at that instant. It lost the 0.1.8 quit to an accept-time `peer_cred()` race, missed clients still reconnecting after the handoff, never reached a settings window (nothing reads the settings socket's `quit` command), and never reached a remote window, which is connected to another machine's server. Any one survivor left the update with no relaunch. The deferred helper had the same gap as a ten-second stall before its SIGTERM fallback.

#### Remote windows reopen after an update

A remote window persists nothing, so the update reads the dial environment it was launched with and the relaunched client spawns it again.

[[crates/scribe-client/src/remote_dial.rs#reopen_env]] keeps `SCRIBE_LAN_DIAL` and the `SCRIBE_REMOTE_*` variables and drops everything else, including the takeover marker: a reopen makes the plain claim an auto-reconnect makes. The stopper reads each client's environment while it runs and writes one record per remote window under `remote-reopen/` in the runtime directory once every client has exited ([[crates/scribe-client/src/remote_dial.rs#save_reopen_records]]). `postinst` writes the same `KEY=VALUE` lines from `/proc/<pid>/environ`. The singleton owner, which is the one plain client an update launches, claims the records at startup through [[crates/scribe-client/src/remote_dial.rs#take_reopen_records]] and spawns one client per record, exactly as the connect picker does. Reading the environment from outside is what lets the first update from an older client reopen its windows too. macOS exposes it for the user's own processes but hides it for Apple's platform binaries.

### Update and restart policy by platform

One update policy exists three times: in bash for Debian packages, in Rust for the Linux deferred restart, and in Rust again for macOS. This table is where the copies are held side by side.

The copies are not unified. `postinst` must work when the client binary cannot run (the Vulkan guard restores an arbitrarily old client), its restart functions are part of the `server-runtime-generation` stamp, and the macOS path is driven by launchd rather than by an installer. A change to any row has to be made in every column that has it, and the tests named under the table fail when the shared decisions drift.

| Decision | Debian `postinst` (bash, root) | Linux client helper (Rust) | macOS (Rust) |
| --- | --- | --- | --- |
| Runs when | every `dpkg` configure, including the in-app `pkexec dpkg -i` | `--finish-update-restart`, after the user approves a deferred cold restart | inside the old server's `install_update`, plus the same approved helper |
| Server replaced when | running binary hash or `server-runtime-generation` differs | never decides; it only cold-restarts | old and new server binary or LaunchAgent definitions differ |
| Handoff signal | `upgrade-status` file, log lines as fallback ([[server#Server#Handoff#Installer status file]]) | none | active-slot marker owned by a new PID, plus the handoff socket gone |
| Handoff wait | 30 s to commit, then 300 s to restore; a committed successor is never stopped | none | 30 s; the watcher is the old server, which exits on the ACK, so it cannot stop a committed successor |
| Handoff failed, old server alive | prompt on `/dev/tty`, or defer when the updater left its flag | is the deferred path | `CompletedRestartRequired`, then the approved helper |
| Handoff begun, never confirmed | leave both servers alone; tell the updater with `update-takeover-unconfirmed`, which reports `Failed` | none | `CompletedRestartRequired`, as for a failed handoff |
| Cold restart steps | `cold_restart_server`: daemon-reload, stop unit, `pkill`, 10 polls of 0.2 s, `pkill -9`, remove both sockets, reset-failed, start | [[crates/scribe-client/src/server_lifecycle.rs#perform_linux_cold_restart]]: sync the GUI environment into the user manager, daemon-reload, stop unit, SIGTERM each server (5 s, then SIGKILL, 1 s), remove both sockets, reset-failed, start, 10 s readiness wait | [[crates/scribe-client/src/server_lifecycle.rs#perform_macos_cold_restart]]: unregister both slots, SIGTERM each server (5 s, then SIGKILL, 1 s), remove sockets and marker, activate the primary slot, 10 s readiness wait |
| Cold restart on a failed step | carries on; only the final `start` decides the result | stopping the unit is best-effort; from there it aborts like macOS and refuses to remove sockets while any server survives | aborts, and refuses to remove sockets while any server survives |
| Server processes found by | `pgrep -u UID -f PATH` for lifecycle; a `/proc` scan keyed on PID, start time and executable hash for retirement and the notes gate | a `/proc` scan for this user's processes whose `exe` link is the server binary | `pgrep -U UID -x NAME` |
| Clients found by | bare PIDs `preinst` captured with `pgrep -f` filtered on `/proc/PID/exe` | `pgrep -x NAME` at restart time, minus itself | PID and start time captured before the bundle swap; a PID whose start time changed is dropped |
| Client stop | SIGTERM, 10 s, then SIGKILL; relaunch is skipped only if that fails too | SIGTERM, 10 s, then refuse: no kill, no relaunch | same as the Linux helper |
| Settle before relaunch | 1 s | 500 ms | 500 ms |
| Remote-window records | one file per PID, written before the clients are signalled and left behind if the stop fails | one file per window, written only after every client has exited | same as the Linux helper |
| Relaunch | one client through `sudo -u` with the user manager's GUI environment | one spawned client, even when the cold restart failed | LaunchServices `open -n -a`, falling back to a spawn |

The differences that are deliberate: only `postinst` escalates a client to SIGKILL, because an install must not be left half done; only the Rust copies wait for readiness, because `postinst` relaunches a client that waits for itself; process matching differs because `-x` cannot match the 17-character `scribe-dev-server` on Linux and macOS has no `/proc`.

The one that was a bug: `postinst` gave a client one second after SIGTERM before SIGKILL while both Rust stoppers gave ten. SIGTERM makes each window flush its restore state on a 200 ms lifecycle tick, so the short window could kill a client mid-write. It is ten seconds everywhere now.

Still divergent and not known to cause harm: the settle delay, the record timing (a `postinst` whose stop fails leaves records a later launch reopens), the lenient `postinst` cold restart, and the missing environment sync and readiness wait in `postinst`.

The two Rust columns are one sequence. [[crates/scribe-client/src/server_lifecycle.rs#cold_restart]] owns the order and the survivor rule, and each platform supplies the steps through a [[crates/scribe-client/src/server_lifecycle.rs#ColdRestartHost]]. Until then Linux ignored every step's result and removed both sockets 200 ms after `pkill -9` whether or not a server was still alive, and matched servers on their command line, which also names an editor opened on the binary. The process primitives behind both hosts signal through `nix` rather than by forking `kill`, and refuse PID 0.

Pinned by: [[test#Test Harness#Server lifecycle#Cold restart runs its steps in one order]] and its neighbours (a fake host), [[test#Test Harness#Server lifecycle#Postinst gives a client the same time to exit]] (Rust reads the window out of `postinst`), the shared `tests/install/fixtures/remote-reopen-record` read by both [[test#GPUI Client Headless Suites#Remote windows reopen after an update]] and the install harness, and the harness's client-stop and `cold_restart_server` cases ([[test#Test Harness#Installer Script Regression Harness]]).

### Configuration

`UpdateConfig` in  controls update behavior: `enabled` (bool) to globally toggle the updater, `check_interval_secs` (u64, minimum 300) for the polling period, and `channel` (Stable/Beta) to filter which releases are considered.

The GitHub API endpoint defaults to the official releases URL and can be overridden with the `SCRIBE_UPDATE_API_URL` environment variable.

## Releases

Server-side release-history fetcher and cache that backs the  panel. Independent of the  auto-update path; reuses only the shared HTTP client in  so connection pooling, DNS, and TLS sessions are shared across the updater and the catalog.

### Release Catalog

In-memory cache held in : an `Option<Vec<Release>>` plus `last_fetched_at`, `last_fetch_was_success`, a `ttl` (defaults to one hour via `ReleaseCatalog::DEFAULT_TTL`), and an `inflight_refresh` flag preventing thundering-herd refreshes.

A `last_refresh_error` string is carried forward into Stale responses. Entries are stale-while-revalidate: when `last_fetched_at` is older than `ttl`, the next request schedules a background refresh and returns `::Stale { releases, reason }` immediately. On no-cache + fetch failure,  returns `Failed { reason }` and does NOT poison the cache. Per-call branches are computed under the lock by  so concurrent callers see the same view of the cache.

### Fetcher

The fetcher is dependency-injected via  (trait); the production implementation is .

It hits `https://api.github.com/repos/sharaf-nassar/scribe/releases?per_page=30` (capped via `MAX_RELEASES = 30`), drops drafts, keeps pre-releases, and runs each release `body` through `pulldown-cmark` (CommonMark + GFM features) → `ammonia::clean` via  before storing it in `Release.body_html`. Tests inject `StaticFetcher` / `PanicFetcher` implementations via the same trait so the cache state machine and render-and-sanitize pipeline can be exercised without live HTTP.

### Dispatch

 routes `::ListReleases` to , which reads the catalog state machine and replies with `::ReleaseList { state }`.

Background refreshes scheduled by the Stale branch run on the existing tokio runtime via  and clear `inflight_refresh` when they finish, regardless of success or failure.

## Configuration

[[crates/scribe-common/src/config.rs#WorkspacesConfig#expanded_roots]] expands `~/` and filters out non-absolute workspace roots for the server and client. Scrollback is clamped to a maximum of 100,000 lines.

Live `ConfigReloaded` handling reapplies workspace roots and recomputes the active project in each region — see [[server#Workspaces#Auto-Naming]].

The config also carries the feature-013 `[remote]` table; the same reload handler pokes the remote-control supervisor so the listener starts, stops, or rebinds live without a restart — see .

`github_ci.enabled` projects into [[crates/scribe-server/src/github_ci.rs#github_ci_enabled]] at startup and on every reload. This atomic eligibility gate defaults off; changing it performs no prerequisite check or network request.

### Current config

[[crates/scribe-server/src/config.rs#CurrentConfig]] on `IpcServerState` is the one copy of the config the server runs on. Startup loads it; `ConfigReloaded` replaces it only when the file parses.

Every setting the server keeps a copy of is re-applied by a successful reload, including `terminal.shell_integration.enabled` (new sessions) and `[update]` (the running updater task), which used to need a server restart.

The owner remembers the file it loaded and re-reads that path, so tests point it at a scratch file; a config handed over already built, or a platform with no config directory, has nothing to re-read and a reload is a no-op. A symlink whose target is missing is an unusable file, not an absent one: at startup it lands on the fallback and on a reload the last applied config stays. Client and server use the same single-read classifier.

A reload that finds the file there and empty does not apply it yet ([[crates/scribe-server/src/config.rs#CurrentConfig#reload]] answers [[crates/scribe-server/src/config.rs#Reload]]`::Unsettled`). An empty file parses as the defaults, and under a running server it is usually an editor that saves by truncating in place and has not written yet: applying the defaults for that instant would switch remote access off under live remote connections where the file turns it on, loosen a clipboard policy the file tightens, and reset everything else until the next reload. The server keeps the applied config and looks again after [[crates/scribe-common/src/config.rs#EMPTY_CONFIG_SETTLE]] (1.5 s) through [[crates/scribe-server/src/config.rs#CurrentConfig#settle]]. Any reload in between overtakes that look, which then does nothing, so a save caught mid-write never runs on the defaults. A file still empty at the second look was emptied on purpose and is applied as the defaults through the ordinary reload path; keeping the old settings until a restart would leave, say, remote access on after the user removed it. At startup an empty file is the defaults at once. "Empty" is decided from the text that is then parsed ([[crates/scribe-common/src/config.rs#read_config_text]]), in one read, so a truncation cannot slip between a size check and the read, and a file of only whitespace counts. A file that has gone is treated the same when the config in force came from a file: some editors save by moving the original away and then creating the new one, and a reload in between would otherwise read "no file" and apply the defaults. Once a blank or absent file has been applied, observing the same state again needs no second look. On the startup fallback a watcher's blank or missing file still needs a second look: if the write that follows is invalid, the server keeps its fail-closed settings. An explicit local `Hello` on fallback accepts a blank or missing file immediately, so a user who cleared the broken file reconnects without a stale warning.

A reload and the second look take turns twice over. Inside [[crates/scribe-server/src/config.rs#CurrentConfig]] one lock covers each from its attempt number to the replacement, so the look cannot pass its "still the latest" check, lose the file to a reload, and then put its defaults on top. And telling the running server is one pass at a time ([[crates/scribe-server/src/ipc_server.rs#apply_current_config]]), for every caller: the passes wait on [[crates/scribe-server/src/config.rs#CurrentConfig#applying]], and each applies the config that is current when its turn comes, so the last pass always leaves the last applied config in force. Only the poke to the remote-control supervisor goes out before that wait, because switching remote access off must not queue behind an earlier pass.

A failed reload keeps the last applied config and is logged, so every reader has one failure policy. Startup, [[crates/scribe-server/src/ipc_server.rs#handle_config_reloaded]], the env-persistence seed, and [[crates/scribe-server/src/ipc_server/remote.rs#remote_supervisor]] all read it. The supervisor used to open the file itself and skip the whole reconcile when it did not parse; its timed look at the network now re-evaluates the trusted-network gate against the applied config, so a roam off a trusted network takes LAN dormant even while `config.toml` is broken.

The settings window saves `config.toml` but only a terminal window's reload path sends `ConfigReloaded`. A `[remote]` edit made with no terminal window open therefore reaches the server through the trusted-network requests the settings window sends, and [[crates/scribe-server/src/ipc_server.rs#reload_config_for_settings_request]] runs the full reload before `AddCurrentNetworkTrusted` and `RemoveTrustedNetwork` poke the supervisor, which then reconciles against the file as saved. The settings process sending `ConfigReloaded` after each save would make that unnecessary.

A connection that opens with `ConfigReloaded`, with no `Hello` before it, is a one-shot reload request: [[crates/scribe-server/src/ipc_server/message_policy.rs#first_frame]] classes it as transient, so it is charged to the transient pool, the file is re-read, nothing is answered and no window is registered. It used to be a legacy claim. The window that registered for the socket made its closing look like the last terminal window going away whenever no real one was open, and the settings window was told to quit 250 ms later. No client sends the frame first: a terminal window sends `Hello` before anything else, and the settings process sends no `ConfigReloaded` at all.

Three reads stay outside it on purpose, each commented where it happens. [[crates/scribe-server/src/hook_ingress.rs#handle_env_changed_dispatch]] and [[crates/scribe-server/src/session_manager.rs#env_persistence_enabled]] re-read the file so that turning env persistence off stops writes before any reload arrives, and they must keep agreeing with each other. [[crates/scribe-server/src/ipc_server.rs#fallback_term_color]] uses the cached snapshot in `scribe-common` because the projection carries no theme.

### Startup fallback

A `config.toml` that is present but cannot be read or parsed never stops the server. [[crates/scribe-server/src/config.rs#CurrentConfig#load_at_startup]] starts it on [[crates/scribe-server/src/config.rs#ScribeConfig#fail_closed]] and keeps the error.

Exiting instead was the one startup path that did so, and it cost sessions: the `--upgrade` receiver loaded config before connecting to the handoff socket, so a typo made it exit, the installer cold-restarted the healthy old server, and the replacement failed on the same file (under `Restart=on-failure` it looped while `systemctl start` reported success). A missing file is not a failure and still means the defaults.

The fallback is not `Default`, which is permissive in places. Each setting through which a PTY program, a remote peer, a local agent or the network reaches something takes its most restrictive value, written out explicitly:

| Setting | Fallback | Default |
|---|---|---|
| `terminal.clipboard.read_mode` | `deny` | `prompt` |
| `terminal.clipboard.write_mode` | `deny` | `allow` |
| `terminal.clipboard.focus_gate_writes` | `true` | `false` |
| `terminal.images.enabled` | `false` | `true` |
| `remote.enabled` | `false` | `false` |
| `remote.lan.enabled` | `false` | `false` |
| `remote.sharing_mode` | `single_controller` | `single_controller` |
| `remote.control_acquisition` | `request_and_grant` | `free_claim` |
| `remote.participant_limit` | `0` | unlimited |
| `agent_api.{read_metadata, read_content, dispatch_action, dispatch_destructive_action, write_input}` | `deny` | `deny` |
| `terminal.env_persistence.enabled` | `false` | `false` |
| `terminal.program_resume.enabled` | `false` | `true` |
| `terminal.program_resume.trust` | none | `pi --session *` |
| `terminal.program_resume.allow_root` | `false` | `false` |
| `github_ci.enabled` | `false` | `false` |
| `update.enabled` (background checks) | `false` | `true` |
| `terminal.preserve_ai_scrollback` | `true` | `true` |

Workspace roots, `terminal.scrollback_lines` and shell integration keep their defaults, as do the size and timing limits beside a denied policy, which nothing reaches. One exception protects data: sessions taken over in a handoff are restored at `MAX_SCROLLBACK_LINES` ([[crates/scribe-server/src/config.rs#CurrentConfig#restore_scrollback_lines]]), because the user's real depth is unknown and a restore truncates for good; sessions created afterwards use the default depth. The two env-persistence gates that read the file themselves fail to `false` on the same error, so they agree with the fallback. Settings only the client enforces (paste confirmation, smart-selection actions) are not the server's to tighten.

The failure is visible in four places. Startup logs it at `error`, which in upgrade mode also lands in the state-dir `server.log`. The error is kept on the owner ([[crates/scribe-server/src/config.rs#CurrentConfig#fallback_error]]). Every local `Welcome` sent while it is set carries one sanitized line of it in `config_fallback` (see [[protocol#Server Messages#Connection#Config fallback notice]]), which is how a client that reconnects after a handoff, and creates nothing, is told. And while it is set, [[crates/scribe-server/src/ipc_server.rs#seed_config_fallback_notice]] paints two dim lines into every newly created session's `Term` before its shell's first output, naming the file, the first line of the error, and what is off; the creator receives them through the same one-shot replay that delivers recovered scrollback. [[crates/scribe-server/src/ipc_server.rs#config_fallback_notice]] shows only the error's first line with control characters removed, since a TOML error quotes the file. Sessions that were already running are not written to. A bare `ServerMessage::Error` was not used for any of this: the client shows it only as a transient toast, and on a connection that has named no create answer it marks the pending-create origin uncertain.

The fallback ends at the first load that succeeds, which replaces every value above (see [[server#Configuration#Current config]]). A client's `ConfigReloaded` is the usual trigger. The first local `Hello` after an interval without a local client rereads even a healthy config: no terminal watcher observed those edits. If the settings the server uses compare equal, it skips the reload fanout and preserves remote participants' clipboard grants. While the fallback is in force every local `Hello` retries, as does a local `CreateSession` through [[crates/scribe-server/src/ipc_server.rs#retry_config_on_fallback]]. A remote peer never causes a re-read. A reload that fails meanwhile keeps the fallback and updates the stored error to the file's current problem. A connected client learns the fallback ended from its own successful reload of the same file, and from the next `Welcome`, which no longer carries the notice; no frame announces it.

Three consequences of the fallback's values are decisions rather than accidents, recorded here for whoever revisits them:

- Shell integration stays on. A user who turned it off gets it in every tab opened before the file is fixed. It is the server's own script in the user's own shell, not a trust boundary, so the default stands.
- New sessions get the default 10,000 scrollback lines while restored ones keep theirs. A tab opened during the fallback is shallower than the user configured until a reload applies the real depth.
- `remote.enabled = false` locks out someone who drives this machine remotely. They cannot reconnect until the file is fixed locally; leaving a listener up on a config that could not be read was judged the worse failure.

### Session defaults

[[crates/scribe-server/src/session_manager.rs#SessionDefaults]] is what the config gives a new session: the clamped scrollback depth, `preserve_ai_scrollback`, and the OSC 52 clipboard policy.

[[crates/scribe-server/src/session_manager.rs#SessionManager]] holds the current set, written at startup and by [[crates/scribe-server/src/ipc_server.rs#apply_reload_to_sessions]] on each applied reload, and stamps a copy on every session it creates or restores. [[crates/scribe-server/src/ipc_server.rs#start_session]] seeds the session's shared flags and its reader's clipboard policy from that stamp, so starting a session opens no config file. A tab opened while `config.toml` is unparsable therefore keeps the last applied policy instead of the struct defaults, the limit a reader trims AI redraw history to is the same clamped depth its grid was built with, and a unit test that starts a session does not read the developer's own config. A session created after the file changed but before a `ConfigReloaded` starts from the previous values and converges with every live session on that reload.

A reload can land after a session is stamped and before it enters the registry, where the reload's walk cannot see it. Each write of the manager's defaults advances an epoch that the stamp records; once the session is registered, [[crates/scribe-server/src/ipc_server.rs#converge_on_current_defaults]] compares the two and, if a reload happened in between, applies the newer defaults to the session's `Term`, its shared flags and its reader's starting clipboard policy. Only a newer epoch changes anything, so a session restored at a deeper history than new sessions get is left alone.

## Hook Channel

Structured IPC by which AI-tool hook subprocesses report state to the server, replacing the OSC-over-`/dev/tty` path that Claude Code v2.1.139 made unusable.

CC v2.1.139 (2026-05-11) intentionally detached the controlling TTY from hook subprocesses, breaking every `printf > /dev/tty` Scribe hook. The replacement is a new `ClientMessage::HookEvent` variant carried on the existing IPC socket and consumed by . Claude Code, Codex, Pi, and the Claude statusline subprocess share its provider-neutral schema. See `specs/003-ai-hook-channel/`.

### Discovery

Scribe injects three env vars into every spawned PTY so hook subprocesses can discover the channel and the helper binary.

The injection site is : `SCRIBE_HOOK_SOCK` (absolute path to the existing server socket) and `SCRIBE_SESSION_ID` (per-PTY UUID minted by `SessionManager::create_session`). Both inherit through the user's shell and the AI tool to the hook subprocess. Absence of either signals "not under Scribe" — the helper exits 0 silently (FR-003).

`SCRIBE_HOOK_HELPER` is the third var: the absolute path to `scribe-hook-helper` for whichever install layout is live, resolved by `shell_integration::find_hook_helper` and injected unconditionally (AI hooks fire even with shell integration off). No packaged layout puts the helper on `PATH`, so a bare-name lookup only ever worked in dev shells with `target/<profile>` on `PATH`. Resolution probes two locations: a sibling of the server executable — which covers both the macOS bundle (`Contents/MacOS/`) and dev builds (`target/<profile>/`) — then `<exe_dir>/../share/<flavor>/scribe-hook-helper`, which covers the prod-deb (`/usr/share/scribe/`) and dev-deb (`/usr/share/scribe-dev/`) installs. When neither hits, the var is left unset and every script falls back to the bare name. All five shell-integration scripts and the three `dist/ai-hook-*.sh` adapters honour the var. It joins the env-persistence exclusion set alongside `SCRIBE_HOOK_SOCK` and `SCRIBE_SESSION_ID`, so an injected path never lands in a restored baseline.

### Emitter

The shared  binary sends one `HookEvent` per invocation, waits for server EOF, then exits 0.

CLI parsing via `clap`; both env vars read; payload built; `ClientMessage::HookEvent` length-prefix-msgpack-framed to the socket via the existing `framing::write_message`. After the write, the helper holds the connection open until the server consumes the transient frame and closes it. That EOF is a reply-free acknowledgement and prevents macOS `getpeereid` from returning `ENOTCONN` when an immediately exiting helper wins the race against the server's post-accept credential check. A 100 ms `tokio::time::timeout` bounds connect + write + server close (FR-012). The helper accepts `--provider=pi` with the same generic event schema; current shell adapters remain in `dist/ai-hook-{claude,codex,statusline}.sh`.

Claude Code and Codex `UserPromptSubmit` adapters both emit `StateChanged { Processing }` followed by `PromptReceived` when the hook payload contains prompt text, so the prompt bar is driven by the same structured hook event for both providers. Codex additionally derives a `TaskLabelChanged` event from the first non-empty non-slash prompt line and maps `PermissionRequest` to `PermissionPrompt`.

### Pi Extension Adapter

Pi has no hook-script mechanism, so its adapter is an in-process TypeScript
extension that drives the same helper CLI the shell hooks drive. Transport,
ingress, the stop classifier, and the schema are untouched.

The full lifecycle, queue, shutdown, and silent-failure oracle is
[[test#Test Harness#Pi Extension Harness]].

It is also the only adapter that reports issue focus. Its `tool_call` handler
reads `event.toolName === "bash"` and inspects `event.input.command` for a
`bd … --claim`, emitting [[server#Server#Hook Channel#Focused issue events]]
with the claimed id. Because the extension already knows `SCRIBE_SESSION_ID`
from its own environment, issue and session come from the same observation —
an exact join, not a guess at whether a generated assignee slug names the agent
in this pane.

Command matching is deliberately conservative, because a false positive pins
the halo to the wrong issue and that is worse than showing none: the segment's
command word must be `bd` (or end `/bd`), `--claim` must appear as its own
token, and the id must be a positional matching an anchored tracker-id pattern
rather than some flag's value. The handler is pure observation — it never
blocks the tool and never mutates `event.input`, so a claim Scribe cannot
report still runs normally.

[[dist/pi-extension.ts#scribePiExtension]] is the Scribe-owned adapter Pi loads
from its user-scope extension directory. It shells out to
`scribe-hook-helper --provider=pi --event=<name> --payload-stdin` and puts every
value-bearing field in the JSON document on stdin, so a prompt carrying
newlines, semicolons, or shell metacharacters lands in a payload rather than in
an argv the process table would publish. The three selector arguments are the
only argv the extension ever builds.

The discovery gate is the same "not under Scribe" signal the helper itself
uses: a missing `SCRIBE_HOOK_HELPER`, `SCRIBE_HOOK_SOCK`, or
`SCRIBE_SESSION_ID` registers **zero** handlers and returns, so an installed
extension is inert in a Pi run that Scribe did not spawn. `PI_SUBAGENT_CHILD=1`
registers nothing for a different reason: a Pi subagent inherits the foreground
pane's `SCRIBE_SESSION_ID` and would otherwise drive that pane's indicator from
a child turn. A third-party launcher that exposes no child marker is outside
what the extension can detect.

A `Symbol.for("scribe.pi.lifecycle-extension")` slot on `globalThis` makes a
second load a no-op rather than a second set of handlers, which is what keeps a
duplicate registration from emitting every event twice. Shutdown releases the
slot, so the successor load after a reload registers normally.

The adapter also consumes the shared `rpiv:ask-user:blocked` event by its
stable literal channel name, without importing the optional questionnaire
package. Only an object payload with boolean `active` is accepted: `true`
overrides the indicator with `state_changed { waiting_for_input }`; `false`
restores Processing for ongoing work or the retained parent state otherwise.
Both use the same bounded serial queue. This records a real mid-tool human
wait rather than inferring it from `tool_call`; malformed payloads emit
nothing. The subscription is released during shutdown.

Background subagents outlive the parent's `agent_settled` edge. The adapter
keeps that parent's state separately and reports Processing while
pi-subagents' current-session fleet has active work. A questionnaire wait takes
precedence over both. When the fleet becomes empty, the adapter restores the
parent's latest state, which may still be Processing, an error, or a retained
assistant message for stop classification.

The optional integration uses Pi's shared event bus and pi-subagents' public
version-1 `status` RPC. It consumes only `fleet.version` and `fleet.totalActive`,
not child text, paths, or guessed start/completion counts. Startup, RPC-ready,
subagent tool results, parent settling, and async/foreground completion,
launch, process-terminal, and child-status events request fresh snapshots.
Ready/startup also recovers work retained across reload. Microtasks coalesce
synchronous event bursts and allow the owner to update its projection first.

Only one reply listener is retained. A newer request removes the old listener,
so late snapshots cannot restore stale work; shutdown removes all listeners
and cancels queued refreshes. Absent pi-subagents or malformed/unsupported
replies leave ordinary Pi lifecycle behavior intact. No polling, filesystem
scanning, dependency import, or extra Scribe transport is added. The active
work and race checks live in
[[test#Test Harness#Pi Extension Harness#Background subagent activity]].

Only documented Pi lifecycle events are used:

- `session_start` → `task_label_cleared`, then `state_changed { idle_prompt }`.
- `input` → `state_changed { processing }`, `prompt_received`, and a derived
  `task_label_changed`, in that order. `source === "extension"` returns without
  emitting, so a machine-injected turn never replaces the user's prompt bar or
  tab label — the same outcome [[crates/scribe-server/src/hook_ingress.rs#is_machine_injected]]
  produces for the shell adapters, decided one layer earlier.
- `agent_start` → `state_changed { processing }` **only** when no captured input
  already accounts for the run. A retry or command-triggered run still reports
  processing; an ordinary prompt does not report it twice.
- `message_end` retains the last assistant text and whether its stop reason was
  an error, and emits nothing. `agent_settled` carries no message payload, so
  the text has to be held from the message that produced it.
  [[dist/pi-extension.ts#assistantText]] tolerates a malformed message by
  returning nothing rather than throwing into Pi's event loop.
- `agent_settled` records `state_changed { error }` for an error stop, otherwise
  `session_stopped { last_message }` for the server's stop classifier to resolve
  into `IdlePrompt` or `WaitingForInput`. Active background work or an open
  questionnaire overrides emission until it ends: background tasks report
  `waiting_for_background`, or `waiting_for_input` when none will wake the
  agent, and background subagents report `processing`.
- `turn_end` and `agent_settled` → `context_changed` from
  `ctx.getContextUsage()` through [[dist/pi-extension.ts#contextPercent]]
  (rounded and clamped to 0-100 so an out-of-range reading cannot paint an
  impossible gauge), skipping a reading equal to the last one sent. Reading at every turn, not only at
  settle, is what makes compaction visible: a long tool-calling run used to
  pin the gauge at its pre-run value, and an auto-compaction inside that run
  (usage drops from ~97% to ~12%) stayed hidden until the run ended. No
  `session_compact` handler is needed — Pi reports `percent: null` until the
  first assistant response after a compaction, so that reading is skipped and
  the next `turn_end` carries the post-compaction value.
- `session_shutdown` → a final `state_cleared` after the queue is retired.

`PermissionPrompt` is never emitted. Pi exposes no documented permission event,
and the recorded gap is that Pi panes show processing where Claude Code would
show a permission prompt — a missing state, never a false one.

[[dist/pi-extension.ts#taskLabel]] reproduces the Codex adapter's normalization
— control characters to spaces, `;` to `,`, whitespace collapsed, 120 code
points — with one deliberate difference: it *skips* slash-command lines and
keeps reading, where Codex stops at the first non-empty line and yields nothing
when that line is a slash command. A Pi turn that opens with `/reload` and then
states the task still labels the tab. Slicing by code point rather than by
UTF-16 unit keeps a multi-byte character from being cut in half.

Emission is serial and bounded. One helper runs at a time, queued behind the
active invocation; the queue holds at most 32 outstanding events and drops the
rest, and each child is `SIGKILL`ed after 100 ms — the same budget the helper
gives itself. Handlers return synchronously and never await an invocation, so a
hung or missing helper cannot stall a Pi turn, and there is no polling timer at
all. Every failure path resolves: a spawn that throws, a child that errors, a
timeout, and a helper path that does not exist all end the same way, silently.

`session_shutdown` is the one handler that returns a promise. It bumps a
generation counter and discards every queued event from the previous
generation, awaits only the in-flight child, then sends `state_cleared`. A
reload therefore clears the pane in roughly one helper timeout instead of
replaying a backlog Pi is no longer running.

#### Session file for cold restart

Every `state_changed` and `session_stopped` the adapter emits carries the
session file as `conversation_id`, which is what lets a cold restart reopen the
session a Pi pane was running instead of starting a new one.

`session_start` reads `ctx.sessionManager.getSessionFile()`, so `/new`,
`/resume`, and `/fork` each rebind it. The server relaunches the pane as
`pi --session <file>`. The path is reported, not the session id: Pi opens a
path directly, but stops at a fork prompt for an id whose session belongs to
another directory, and a restored pane has nobody to answer it. A file Pi has
not written yet (no message so far) is still reported, because `--session` on a
missing path starts an empty session there.

A path longer than the 256-character conversation-id cap, or one holding a
control character, is withheld: ingress would truncate or strip it into the
name of a different file. So is an ephemeral `--no-session` run, which has no
file. Those panes restart fresh. Flags typed after `pi` are not replayed. See
[[test#Test Harness#Pi Extension Harness#Session file for cold restart]].

#### Background task wait

A settled parent with running pi-background-tasks work reports a wait instead
of reaching the stop classifier: `waiting_for_background` when a task will wake
it, otherwise `waiting_for_input`, because nothing else will resume it.

The adapter reads pi-background-tasks' public EventBus v1 API: `status` requests
on `pi-background-tasks:request:v1`, replies on `pi-background-tasks:response:v1`
matched by the newest `request_id`, and task snapshots on
`pi-background-tasks:terminal:v1`. A running task wakes the agent only with
both `notifyOnCompletion` and `triggerOnCompletion`, because only then does its
completion notification start another turn, and a waking task takes
precedence. Any other running task, such as a server started with
`triggerOnCompletion:false` or a `/bg` task, leaves the agent waiting on the
user; snapshots do not say who launched a task. When the last running task
ends, the retained reply reaches the stop classifier. Session start, every
`turn_end` (which follows the tool results that launch tasks), settle, and
terminal frames request fresh snapshots.

A terminal frame for a tracked task keeps the wait until the wake-up turn's
`agent_start`. Restoring the parent state first would flash the settled state
between completion and wake-up. `turn_end` also clears that pending wake,
because a completion delivered mid-run is consumed by the next turn. Pi
subagents keep precedence and still report Processing. The oracle is
[[test#Test Harness#Pi Extension Harness#Background task wait]].

A status request that reaches pi-background-tasks before its own
`session_start` fails and is ignored, so a task that survived a reload is
first seen at the next turn boundary or terminal frame. An older helper or
server drops the unknown state, so a partially upgraded install shows
Processing through a background wait: never a false idle or notification.

#### Mirror rendering

The adapter is also the producer behind [[server#Tab Mirror Streams]]: it
renders Pi's fullscreen UI a second time at a tab mirror's size and streams
the frames through the helper.

In TUI mode it spawns one `scribe-hook-helper --provider=pi
--event=mirror_stream` for the session's life and, while a viewport is set,
renders every frame twice. The second render reuses
pi-tui's own compositor: `TuiAltScreen.prototype.doRender` is wrapped to run
first against a terminal facade reporting the mirror's columns and rows, with
the per-size render fields (`previousScreen` and its siblings, the overlay
layouts, the image protocol) set to the mirror's copies and the primary
`ScrollView`'s scroll fields set to the mirror's own. Mirror first, tab second,
so every side effect the tab depends on (the editor's wrap width, overlay
hit-test bounds, scroll geometry) is left as the tab's render set it. The
captured ANSI diff goes up the helper's stdin as one JSON line per frame,
tagged with the grid it was drawn for.

Between the two renders every own field of the TUI is put back as the tab left
it, not only the named ones. The named fields are what the mirror keeps from
one of its frames to the next; anything else its render writes is either state
for the mirror's size or an input the frame consumes, and the tab's render
must find both untouched. pi-tui 1.6.0 added such an input, the
`contentChanged` flag that lets a frame reuse the previous frame's component
output: restoring only named fields let the mirror's render clear it, and the
tab stopped drawing changes while a mirror was open. The `ScrollView` gets
back only its named scroll fields, because the rest of its state is the
scrollbar's hide timer, which a scroll step replaces and a field restore
cannot bring back.

The mirror follows the transcript's end until a `scroll` command arrives,
which steps the mirror's own `ScrollView` copy, so the two views scroll
independently and the tab's position is never moved by the mirror. Images are
rendered as their text fallback in the mirror, since uploads would go to the
tab's terminal. `Text`, `Markdown`, and any transcript component that keeps a
one-width `cachedLines` cache (pi-coding-agent's `VisualLinePreview`) get a
side cache of the last two widths, because two viewports otherwise evict each
other every frame and re-render the whole transcript twice; with it the second
render costs about as much as the first. Regular (non-fullscreen) mode renders
nothing here, and the mirror keeps re-wrapping the grid itself.

All of this rides on pi-tui internals, and Pi updates on its own schedule, so
the patches are built to keep a pi-tui release away from the tab. They are
installed when a viewport arrives and removed when it is cleared, at
`session_shutdown`, and when the mirror render is disabled, so a session
nobody mirrors runs pi-tui as shipped. Each patch wraps pi-tui's method and
calls it instead of copying its body. A copy of `Container.render` kept
recording the click layout under a field pi-tui 1.6.0 renamed, which froze
click routing in every Pi session and left a clicked prompt focused on an
editor that was no longer on screen
([the incident](../docs/solutions/runtime-errors/pi-tui-method-copy-froze-click-routing.md)).
Removing a patch restores the method only while the wrapper is still the
installed one; under another extension's later wrap it becomes a pass-through.

The pi-tui classes are imported lazily, the prototype methods and the
per-instance fields are checked before any swap, and a missing name or a
throwing render disables the mirror render for the session, which leaves the
mirror on Scribe's scaled copy.
A server without mirror streams closes the helper's connection at once; the
extension respawns it three times, five seconds apart, then stops asking.

#### Tab reference paste markers

A pasted `scribe://tab/<uuid>` reference shows as `[scribe-tab N]` in Pi's
editor, like Pi's own `[paste #N]` markers, while everything downstream of the
editor still receives the full URI.

In TUI mode [[dist/pi-extension.ts#tabReferencePaste]] is a terminal-input
listener that rewrites a bracketed paste bound for the focused component, so
every paste path goes through it and typed text is never touched.
[[dist/pi-extension.ts#tabReferences]] patches that editor once, wrapping
`expandPasteMarkers`, which submit and `getExpandedText` both run, to turn markers
back into references, and `segment`, to make each marker one atomic segment for
cursor motion and backspace. Each editor keeps its list of references under a
global symbol, so a reloaded extension extends the same numbering. Numbers are
never reused within an editor, so an undo cannot restore a marker that now
names a different tab. A focused component without both pi-tui methods gets the
raw paste.

#### Tab reference links

A plain click on a tab reference in fullscreen Pi opens the tab. Pi opens
clicked OSC 8 links itself through `xdg-open`, so the adapter makes references
links and takes those clicks over.

A Markdown transformer, [[dist/pi-extension.ts#linkTabReferences]], turns each
bare reference in user and assistant text into an autolink, leaving code spans,
fenced code, and existing link syntax as written. Pi renders autolinks as OSC 8
hyperlinks only for terminals it knows, so
[[dist/pi-extension.ts#enableScribeHyperlinks]] marks a `TERM_PROGRAM=Scribe`
terminal hyperlink-capable. [[dist/pi-extension.ts#installTabLinkOpener]] wraps
the live TUI's `openUrl`: a whole tab reference runs `scribe action
focus-session <reference>` through the pane's own flavor CLI (see
[[dist/pi-extension.ts#scribeCli]]), which the server routes to the tab's window (see
[[server#Server#Agent API#Actions and input#Focus resolves the session's window]]),
and a failure becomes a Pi warning notice. Every other link keeps Pi's opener,
and shutdown restores it. Regular mode has no `openUrl` and is left alone;
Ctrl+click works there as in any pane.

#### Clipboard over a remote attach

A copy made inside Pi reaches the machine a window is attached from, not only
the host's own clipboard.

Pi writes the clipboard with the host's `xclip` or `wl-copy` and adds an OSC 52
write only when it sees an SSH or mosh marker. A pane's shell is spawned by the
local server with the host's `DISPLAY`, so a window attached through
[[server#Remote Control]] carries no such marker and the copy would stop at the
host. [[dist/pi-extension.ts#scribePiExtension]] therefore sets
`PI_CLIPBOARD_OSC52=1` in Pi's own process when the variable is unset, which
makes Pi send OSC 52 after the host write; an explicit value is kept. The write
then follows [[server#Sessions#Clipboard Gating]] like any other OSC 52, so the
configured `write_mode` applies and the copy goes to one connection: the desktop
that typed into the session last
([[server#Sessions#Clipboard Gating#Who a request goes to]]). That is the machine
the person using Pi sits at, whether or not the host shows the window too. A
prompt for the write is that desktop's alone to answer
([[server#Sessions#Clipboard Gating#Only the addressee answers]]), and an
"always" given from another machine is kept for that device
([[server#Sessions#Clipboard Gating#Always from a remote controller]]). The
variable lives in the adapter rather than the session environment because it
names another tool's setting and only Pi reads it.

### Pi Extension Installation

Scribe installs Pi integration once at user scope and repairs only extension content it owns.

`dist/setup-pi-extension.sh` copies the marked packaged source atomically to
`~/.pi/agent/extensions/scribe-ai-integration.ts` with mode 0644. Identical
content is a no-op; stale marked content is replaced through a temporary file.
An unmarked regular file, symlink, dangling symlink, directory, or other
non-regular target is left untouched with a readable error. Setup never edits
Pi's `settings.json`, never creates a project-local extension, and preserves
unrelated sibling extensions, avoiding Pi's duplicate user/project load.

[[crates/scribe-client/src/hook_setup.rs#repair_pi_extension_if_enabled]] finds
the packaged source in the macOS app bundle or the active Linux flavor's share
directory. Packaged startup and a settings false-to-true transition call the
same repair path when `terminal.pi_integration` is enabled; failures remain a
notice, never a blocked Scribe or Pi launch. New Pi processes load repaired
content, while disabling integration leaves the flavor-neutral file installed
so stable and development packages do not fight over ownership.

Debian `postinst` does not run the script. It used to, behind its own bash scan
of `config.toml` for `terminal.pi_integration`; that second copy of the
decision ran as root and could only drift from the config loader's, so the
startup repair above is the one installer on Linux and the extension appears
at the first client start after an install rather than during it.

Both Debian flavors ship the source and setup script from
`crates/scribe-server/Cargo.toml`, and `postinst` installs for a known target
user or defers safely until that user starts Scribe. The macOS bundle copies the
same assets through `dist/macos/build-dmg.sh`. Rollback disables the provider
first; removing the managed target is optional, and the next enabled packaged
startup repairs it. See [[test#Test Harness#Pi Provider Compatibility#Installation, repair, and rollback]].

### Ingress

The server dispatches `ClientMessage::HookEvent` on a transient connection (no `Hello`, no `Welcome`, no reply), charged to the separate 16-slot transient pool described in [[server#Startup#Local Admission]].

The pattern mirrors `CheckForUpdates` / `ListReleases` at `ipc_server.rs` `establish_client_window`. `hook_ingress::handle` looks up the session in `LiveSessionRegistry`, translates the `HookEventKind` to a `MetadataEvent`, and forwards into  — the same downstream pipeline the deleted OSC parser used, unchanged.

`PromptReceived` and `TaskLabelChanged` payloads are additionally screened by [[crates/scribe-server/src/hook_ingress.rs#is_machine_injected|is_machine_injected]]: harness wakeups, task notifications, and continuity blocks arrive through `UserPromptSubmit` as user-role turns whose text opens with a bare XML tag (`<system-reminder>`, `<task-notification>`, …). Those events are dropped so the prompt bar and tab label only ever show text the user actually typed; the accompanying `StateChanged { Processing }` still flows, since the AI really is processing the injected turn.

`HookEventKind::EnvChanged` bypasses metadata dispatch. [[crates/scribe-server/src/hook_ingress.rs#handle_env_changed_dispatch]] checks the file before recording a baseline or folding a delta. [[crates/scribe-server/src/env_store/mod.rs#EnvStoreState#schedule_persist]] checks the applied setting under the persistence permit before arming the 100 ms debounce (see [[server#Env Persistence#Runtime Enable/Disable Transitions]]). A session that arrives without an `env_envelope_id` has one minted in place by [[crates/scribe-server/src/hook_ingress.rs#bootstrap_envelope_id|bootstrap_envelope_id]] on its first foldable delta, so persistence starts without waiting for a restart; see [[server#Server#Env Persistence#Envelope Id Minting|Envelope Id Minting]].

### Focused issue events

`HookEventKind::IssueFocused { issue_id }` binds a live agent to the exact tracker issue it is working on, feeding the Beads Flow live-agent halo.

It routes like `EnvChanged` rather than through `translate`: there is no `MetadataEvent` for it, so [[crates/scribe-server/src/hook_ingress.rs#handle|handle]] short-circuits and calls [[crates/scribe-server/src/ipc_server.rs#set_focused_issue|set_focused_issue]], the seam the focused-issue registry already owns. That seam keeps the unknown-session drop, the no-change short-circuit, and the local-owner delivery gate in one place, so ingress adds no second registry.

The id is validated by [[crates/scribe-server/src/hook_ingress.rs#accepted_issue_id|accepted_issue_id]] and **dropped, never truncated**, when blank or longer than `ISSUE_ID_CAP_BYTES` (128, matching the board's own `MAX_ID_CHARS`). Every other capped field on this channel is truncated because a clipped prompt or label still says something true; an identity does not survive that treatment, since a clipped id either matches no issue or silently names a different one.

There is no clearing variant. The binding already dies with the session through `StateCleared`, session exit, and disconnect, so an adapter that only ever sets it cannot strand a stale halo. That is what keeps the event provider-neutral: an adapter reports *what it observed*, never lifecycle bookkeeping.

The synthetic `AiProvider::System` variant in  is the provider id for non-AI hook events. The helper accepts `--provider=system` (via ) so env-delta events can flow through the same wire format as AI hooks. `System` is intentionally absent from  so UI surfaces that list AI providers (pickers, new-tab launchers, integration settings) never display it.

### Stop Classifier

 maps a `SessionStopped` event's last-message text to `IdlePrompt` or `WaitingForInput`.

One provider-independent Rust function (with inline `#[cfg(test)]` rule tests) replaces the per-provider shell heuristics in the deleted `detect-claude-question.sh` and `detect-codex-question.sh`. Rules: strip fenced code blocks, take the last ~20 non-empty lines, return `WaitingForInput` on trailing `?`, question phrases (`would you like`, `should i`, …), or approval/review phrases.

### Schema

`HookEvent { session_id, provider, kind }` with nine `kind` variants on the wire.

`StateChanged`, `SessionStopped` (server-classified), `StateCleared`, `PromptReceived`, `TaskLabelChanged`, `TaskLabelCleared`, `ContextChanged`, `EnvChanged`, `IssueFocused`. Server-side caps: prompt and task-label 256 chars, last-message 16 KiB. `EnvChanged` is the env-delta variant added by feature 006: `added` / `removed` are filtered through the  and the `baseline_ready: true` flag flips capture into baseline-record mode (see the `EnvStoreState` section below). See  and `specs/003-ai-hook-channel/data-model.md`.

### Adding a Provider

A new AI tool provider plugs in via one adapter, shell script or in-process extension. No transport, server, or env-var changes.

Concretely: (1) add a variant to `AiProvider` in `crates/scribe-common/src/ai_state.rs` with `id`, `display_name`, `binary_name`, and resume capability; (2) teach the provider's documented integration to invoke `scribe-hook-helper --provider=<id> --event=…`; (3) install that integration through the provider's supported user-scope mechanism; (4) package the integration and setup assets. Pi completes the shared Rust boundary first: `AiProvider::Pi`, config gating, helper parsing, IPC compatibility, and handoff safety exist before its provider-specific lifecycle adapter. Events from a provider not yet recognized by the running build are dropped silently per FR-014.

Step (2) is a shell script only because Claude Code and Codex expose hook
commands. A tool that instead exposes an in-process plugin API supplies the
same helper invocations from there — see [[server#Server#Hook Channel#Pi Extension Adapter]],
which replaces steps (2) and (3) with one TypeScript file and its installer
while leaving step (1) and step (4) unchanged.

### Safety Contract

Hook subprocesses must never break the AI tool — even outside Scribe.

The helper exits 0 in every code path (FR-007), writes nothing to stdout (FR-008) or stderr (FR-009), does not open `/dev/tty` (FR-010), and bounds its connect+write+server-close wait to 100 ms (FR-012). The one deliberate exception is `--event=mirror_stream`, which is not an event at all but the long-lived bridge of [[server#Tab Mirror Streams]]: it writes the server's JSON commands to stdout for the Pi extension that spawned it, and lives as long as that extension keeps its stdin open. Absence of `SCRIBE_HOOK_SOCK` or `SCRIBE_SESSION_ID` is the canonical "not under Scribe" signal — the helper exits 0 silently (FR-003). The same holds for unreachable sockets, dead Scribe servers, malformed args, or any other failure. This contract is what makes the AI tool's view of "is Scribe installed?" identical to "is the channel reachable right now?", so Scribe-installed hooks run safely in cloud sessions, subagents, SSH, and CI (FR-025).

## Tab Mirror Streams

A program may render its own screen a second time at a tab mirror's size and stream those frames to the mirror, which a scaled copy of the tab can never show. [[crates/scribe-server/src/mirror_stream.rs]] pairs such a stream with the window viewing the mirror.

A tab mirror ([[client#Client#GPUI Titlebar#Tab mirrors]]) otherwise re-draws the pane's published grid, which cannot show a full-screen program larger than its tab. The only producer today is the Pi extension ([[server#Server#Hook Channel#Pi Extension Adapter#Mirror rendering]]).

### A stream and its viewer are paired per session

A session's stream and the window mirroring it are registered against each other, so viewport changes flow down to the stream and frames flow up to the window, and either side leaving tells the other.

The stream is a local connection whose first frame is `ClientMessage::MirrorStreamAttach { session_id }`, opened by `scribe-hook-helper --event=mirror_stream` because the extension cannot speak the msgpack IPC itself. The helper bridges JSON lines on its pipes to frames on the socket: `{"cols","rows","frame"}` lines on stdin become `ClientMessage::MirrorFrame`, and the server's `MirrorViewport` and `MirrorScroll` come back out as `{"cols","rows"}` and `{"scroll"}` lines. Like a window the connection is long-lived, so it is charged to the client admission pool rather than the one-shot transient pool; like every other non-`Hello` first frame it is refused over a remote transport. [[crates/scribe-server/src/mirror_stream.rs#serve]] registers it for the session (a newer stream for the same session replaces an older one, which then relays nothing), hands it any viewport already waiting, relays every frame to the viewing window as `ServerMessage::MirrorOutput`, and on exit sends that window `MirrorFeed { available: false }` so the mirror returns to its own rendering. A stream for a session the server does not know is closed at once.

The viewer side is the window's own session connection. `ClientMessage::MirrorViewport { session_id, size }` records the window as the session's viewer and the grid it wants, is forwarded to the stream when one is attached, and is always answered with `MirrorFeed { available }` so the window knows whether to expect frames; a later viewport (a resize) repeats the exchange. `MirrorClose` and the window's disconnect ([[crates/scribe-server/src/mirror_stream.rs#viewer_disconnected]]) both tell the stream to stop with a zero-sized viewport, so a program never renders frames nobody receives. `MirrorScroll` is relayed to the stream, which owns the mirror's scroll position. Every viewer message is honoured only from the window that owns the session ([[crates/scribe-server/src/ipc_server.rs#dispatch_mirror_message]]), so one window cannot read another's screen through its stream. The frame payload is relayed verbatim: the server parses nothing, and the client runs its own display-only terminal over it. See [[test#Test Harness#AI Hook Helper#Mirror stream bridges pipes and socket]] for the helper's bridge.

## Shell Integration

Shell integration detects the user's shell (Bash, Zsh, Fish, Nushell, PowerShell) once per launch and injects startup scripts via shell-specific mechanisms.

Bash uses `--rcfile` to load the integration script, which sources startup files itself; on macOS it mirrors Terminal's login-shell behavior by preferring `~/.bash_profile`/`~/.bash_login`/`~/.profile` before falling back to `~/.bashrc`. Zsh uses `ZDOTDIR` wrapping; because Scribe's zsh is likewise non-login, the integration script emulates the Darwin login-profile pass from the pre-rc `.zshenv` bootstrap — sourcing `/etc/zprofile` (path_helper) and `~/.zprofile` (typically `brew shellenv`) under a `_SCRIBE_LOGIN_PROFILE_SOURCED` guard — preserving the real zshenv → zprofile → zshrc order. The zsh startup tests source a process-unique copy of the shipped script with exactly its `uname` command substitution replaced by controlled platform text, so Darwin, guard, and non-Darwin coverage retains real source semantics without a test-owned nested `uname` subprocess; the helper also checks child status and reports stderr. Fish and Nushell extend `XDG_DATA_DIRS` so vendor autoload directories are discovered, and both scripts drop the injected entry again as their first act — autoload is over by the time they run, and left in place the server-private path is inherited by every child the session spawns and is recorded in the env baseline as if the user had exported it, so the server would restore it into later sessions. Each script matches the entry on its trailing `/shell-integration` component, which is how all four install layouts end the scripts directory, and unsets the variable outright when nothing else was in it. `nu_strips_the_injected_xdg_data_dirs_entry` pins the nushell half against the shipped script, reading the value back out of a child process and out of the snapshot that feeds the baseline. PowerShell starts with `-NoExit -File` so the integration script is dot-sourced into the interactive session. When `SHELL` is missing, Scribe falls back to the account's login shell from the user database, and default sessions spawn that resolved shell explicitly so Finder- and launchd-started macOS installs do not inherit a stale shell choice.

AI and shell-tool tabs use the same integration load as a plain tab; no `SCRIBE_AI_TAB` mode is injected. Bash applies a staged restore delta while sourcing the integration script. Zsh and fish normally defer that apply to a self-removing first-prompt initializer, but a provider launch exits before its first prompt, so the server-appended `-c` command consumes and deletes the staged file after user rc/config and before the provider runs. Plain zsh and fish tabs still let the initializer emit the baseline before recurring delta capture begins. Handler registration order plus a capture-ready guard prevents the first prompt from persisting rc-only exports as user-session deltas.

Shell prompt hooks emit OSC 7 CWD updates, OSC 133 prompt marks, and OSC 1337 `ScribeContext` payloads carrying remote-host and tmux-session labels. Each shell's preexec hook also emits an OSC 1337 `ScribeAiLaunch=<provider_id>` sentinel (see ) when the user runs `claude` or `codex`, so the  re-arms before the AI tool emits its initial `\x1b[3J`. This is the counterpart to clearing `ai_provider` on `OSC 133;A` (shell-prompt return): plain shell sessions cleanly leave the filter, and `<tool> --resume` cleanly re-enters it without losing scrollback in between.  also synthesizes a follow-up `ServerMessage::AiStateCleared` on this same `OSC 133;A` whenever the session's live `ai_state` was active, so the client clears its , notification tracker, and  `LaunchKind::Ai → Shell` binding in lockstep with the server's internal filter — covering the common case where Claude Code or Codex exit without an explicit `StateCleared` hook event. zsh/fish/nushell/powershell detect the AI binary inside their per-command preexec hook; bash uses a `trap … DEBUG` handler gated on `BASH_SUBSHELL == 0` so subshell expansions during `PROMPT_COMMAND`/`PS1` evaluation do not emit spurious sentinels. Because a DEBUG trap action runs as a command before every interactive command, the handler would otherwise leak its own name into the special `$_` variable; the trap captures `$_` in its action string (`trap '__scribe_emit_ai_launch "$_"' DEBUG`, where `$_` still holds the previous command's last argument at trap-fire time) and restores it as the handler's final command, so an interactive `echo $_` keeps the user's previous last argument. `$?` needs no such handling — bash preserves the exit status across DEBUG traps. zsh's `$_` is unaffected because its `preexec` hooks do not reset it the way a bash DEBUG trap does.

Both deb flavors and the macOS DMG ship all five integration scripts. `crates/scribe-server/Cargo.toml`'s `scribe` and `scribe-dev` asset tables install bash, zsh, fish, nushell, and powershell scripts under `/usr/share/<flavor>/shell-integration/`, mirroring the layout `find_scripts_dir` probes; `dist/macos/build-dmg.sh` copies the whole `dist/shell-integration` tree into `Contents/Resources/`. Nushell and PowerShell were previously missing from the deb tables, so those two shells had no integration on Linux installs at all.

Launch-path lookups are cached only where the answer cannot change. `find_scripts_dir` classifies its hit as packaged (a deb's `/usr/share/<flavor>/shell-integration` or a DMG's `Contents/Resources/shell-integration`) or dev (a repo checkout's `dist/shell-integration`, found by walking up from the executable), and memoizes only the packaged one in a process-wide `OnceLock`. Those scripts ship inside the install and cannot move while the server runs, so every launch after the first skips the probe stats; a dev build re-resolves on every launch, which is what keeps `dist/` editable and re-layout-able under a running server. A failed probe is likewise never cached. Shell detection is folded the same way: `ResolvedShell::for_request` is the launch's only `detect_shell` call, and both `integration_script_path` and `build_env` take that `ShellKind` instead of re-deriving it from the binary path, so the unknown-shell diagnostic is emitted once at the detection site rather than from the env builder.

`scribe.nu` is the version-sensitive one: a parse or eval error there is fatal to the whole autoload file, so the script silently contributes nothing — no OSC marks and no env-delta capture — rather than degrading. Four nushell rules it has to respect: a custom command whose parameter is a required positional cannot be fed from a pipeline (pass the value as an argument instead); `char esc`, `char bs`, and `char ff` no longer exist, so escapes are spelled `\u{1b}`/`\u{08}`/`\u{0c}` inside `$"…"` strings, which is also the only interpolation form that collapses `\\` into the single backslash the OSC ST terminator needs; `into string` maps over a list element-wise instead of joining it, so list-valued env vars such as `PATH` are joined on `char esep` before they enter a snapshot; and the JSON escaper spells leftover C0 controls as `\u00XX`, because the script appends OSC sequences to `PROMPT_INDICATOR` and a single raw ESC in the payload would make the server reject the entire baseline emit. Its snapshot is a table of `{name, value}` pairs rather than a record, which is what lets `group-by` do the diff and what keeps `$env.__SCRIBE_ENV_LAST` a single value the baseline emit writes once instead of twice.

`scribe.fish` is the list-sensitive one: fish has no scalars, so every value the env-delta path touches is a list, and the two failure modes are silent. Command substitution turns an empty string into a ZERO-element list and a multi-line one into an element per line, so `__scribe_json_escape` funnels every stage through `string collect` — a bare `printf` result would collapse the caller's accumulator into a cartesian product with nothing, and fish then drops an unquoted `$added` from the argv entirely rather than passing `{}`, which is why a single `set -gx EMPTY ''` used to make the server record an empty `StartupBaseline`. A `.` guard rides through the escaper because `string collect` trims the newline `string replace` prints after each result. The snapshot reads values as `"$$name"`, double-quoted: an unquoted indirect read expands a list-valued export such as `PATH` to one element per component, so the recorded value stops being what a child process receives. Quoting is also what gets the separator right, and the reason no explicit join belongs here: fish joins a quoted list on the variable's own delimiter — a colon for a path variable, a space for every other list — which is exactly the byte sequence it hands a child process, so `PATH` is recorded as `a:b:c` and restores through `set -gx PATH '…'` as the same multi-entry list rather than as one entry that breaks command lookup. Path-ness is a per-variable flag, not a naming convention (`set --path FOO` is colon-joined, `set --unpath MANPATH` is not), so a hand-rolled join would have to read it back out of `set --show` on every prompt. The baseline and the per-prompt delta are one function called with and without `--baseline`, so there is a single `printf` emit site and the two payloads cannot drift apart in escaping or quoting; `fish_payload_interpolations_are_quoted` pins that line's interpolations, and two tests drive the shipped script under the checked-in `tests/fixtures/fish-hook-helper-recorder.fish`, which records argv and stdin to the `SCRIBE_RECORD_PATH` environment path: `fish_env_payload_survives_empty_and_list_values` asserts the empty-valued, list-valued, and multi-line entries all survive into the baseline, that the delta pairs each changed name with its own value, and that no environment value reaches argv, and `fish_env_snapshot_joins_path_variables_like_fish_exports` pins `set --path`/`set --unpath` against the recorded separator and round-trips the real `PATH` — recorded value read back out of the diff cache, compared against what a child process actually received, then fed back through fish's own restore form. `fish_env_payload_escapes_every_control_character` covers the escaper's last stage: like nushell's, it spells every C0 control without a short escape as `\u00XX`, behind one `string match` so an ordinary value pays for a single extra builtin. Before that a raw ESC in any exported value (a `LESS_TERMCAP_*` colour, a prompt fragment) made the helper reject the whole document, and a session with no baseline has every later delta dropped.

`scribe.zsh` builds the same document one character at a time, and reads each character's code with `(( hex = #c ))`. It used to spell that as `$(printf '%d' "'$c")`, one fork per ordinary character of every exported value: 20,000 characters took tens of seconds on a loaded machine against a third of a second now. `zsh_json_escape_round_trips_without_a_fork_per_character` refuses that spelling in the shipped function and, where zsh is installed, decodes what the function prints back to a value with controls, quotes and multi-byte characters in it.

Both fish and nushell diff the environment in linear time, which they reach through their own hash tables rather than through a data structure the script builds. Fish has no associative array, so the cache is dynamically named globals: `__scribe_envm_<NAME>` holds the value last emitted for NAME, `set -q`/`$$key` are variable-table lookups, and `__scribe_env_last_names` exists only so a removal sweep has something to walk — and that sweep is skipped entirely unless the number of names the pass found already cached is short of the cached count, which happens exactly when something was removed. The keys are written `--unpath` because fish makes any variable whose name ends in `PATH` a path variable and the key inherits the tracked name. Fish capture excludes the exact name `SHLVL`, already in the server's persistence exclusion set: fish 3.7 lists it in `set -nx` even when a non-interactive shell did not inherit it, but `set -q -x SHLVL` reports it absent, causing a false removal whenever another export is deleted. The recorder driver removes inherited `SHLVL` so the existing payload regression reproduces this independently of the test runner; it also verifies a distinct `SHLVL_PROBE` export remains captured. Names fish cannot spell as identifiers are dropped from the delta rather than reported wrong: indirect expansion stops at the first character outside `[A-Za-z0-9_]`, so a `BASH_FUNC_x%%` inherited from bash reads back as `%%`, and `set` refuses it as a key outright. Nushell instead builds its snapshot with `items` — one pass handing over each value directly — and pairs the two snapshots with a single `group-by` on their concatenation, tagged with a `side` column so a lone row is recognisable as an addition or a removal. Both replaced per-variable scans: `contains -i` over the whole cache in fish, `$name in $prev_names` plus `$prev | get $name` (a list scan and a record scan) in nushell, with nushell's `reduce`/`upsert` snapshot rebuilding the entire record per variable on top. Measured against the merge base at 60/120/240 exported variables, per-variable cost rises with the variable count before and falls toward a constant after; at the 60-variable baseline the env-delta path costs 14.3 → 2.8 ms per fish prompt and 7.1 → 2.8 ms per nu prompt, and fish stops forking altogether (7 → 4 spawns and execs, its OSC-only floor) because the `seq`-driven index loops are gone. Figures in `specs/017-audit-findings-triage/baselines.md`.

Every helper emit — the five shells' env baseline/delta and the two AI adapters' prompt, task-label, and assistant-message events — hands its payload to `scribe-hook-helper` as a JSON document on **stdin** (`--payload-stdin`), leaving argv holding only fixed selectors. `/proc/<pid>/cmdline` is world-readable, so the previous `--added-json=`/`--text=` form widened every exported secret and every prompt to all local accounts; and a single argument cannot exceed `MAX_ARG_STRLEN` (128 KiB), so an environment or a prompt past that made `execve` fail with `E2BIG` and — because the callers ignore the exit status by design — dropped the event with no diagnostic at all. Measured on the shipped scripts, a ~185 KiB environment delivered zero baseline frames before the change and one full frame per shell after it. Composition is a `printf '{"added":%s,"removed":%s}'` (nu and PowerShell concatenate the same document), so no shell grew a second escaper; PowerShell additionally pins `$OutputEncoding` to UTF-8 inside the sender, because native-command stdin is re-encoded on the way out and an ASCII setting would rewrite every non-ASCII byte as `?`. The helper drains stdin before any other check so a writer holding more than a pipe buffer cannot block, and caps the document at 8 MiB and 5 s. Only the fixed selectors (`--state`, `--conversation-id`, `--fill-percent`, `--baseline-ready`) keep an argv form; the value-bearing flags (`--text`, `--label`, `--last-message-file`, `--added-json`, `--removed-json`) were accepted for a transition period and are removed, so a call that still passes one fails to parse and is dropped silently. The Claude and Codex `stop` adapters lost their `mktemp` hand-off in the same move, so the assistant's last message no longer touches disk and each `stop` event costs one exec less.

None of that capture machinery runs when persistence is off. [[crates/scribe-server/src/session_manager.rs#build_pty_options|build_pty_options]] exports `SCRIBE_ENV_PERSIST` (`1`/`0`) alongside `SCRIBE_HOOK_HELPER`. Bash and PowerShell read it after their direct restore apply; zsh and fish first register only their one-shot post-rc restore initializer, then return before defining or registering any capture helpers. Nushell, where a top-level `return` is a hard error, gates its two side-effecting blocks on the same value instead. Skipped are the baseline snapshot, its `--baseline-ready` fork, the recurring per-prompt hook, and with it every per-prompt snapshot, diff and helper fork; the one-shot zsh/fish initializer still consumes a staged restore file, and OSC 133/7/1337 marks are untouched. Absence of the var means a server that predates the gate, and keeps the old always-emit behavior. `SCRIBE_ENV_PERSIST` joins [[crates/scribe-server/src/env_store/delta.rs#EXCLUSION_SET|EXCLUSION_SET]] for the same reason `SCRIBE_HOOK_HELPER` does. One [[crates/scribe-server/src/session_manager.rs#env_persistence_enabled|env_persistence_enabled]] read per launch feeds both this var and the restore-apply decision, so a session cannot see the feature enabled in one half and disabled in the other; the value is then fixed for that shell's lifetime, which is the spawn-time half of [[server#Env Persistence#Runtime Enable/Disable Transitions]].

AI tool state and prompt/task-label/context-fill updates do **not** travel through shell integration. They use the structured hook channel. The installer scripts `setup-claude-hooks.sh` and `setup-codex-hooks.sh` register thin `dist/ai-hook-{claude,codex}.sh` adapters that invoke `scribe-hook-helper` for every event. Linux installs place them under `/usr/share/{scribe,scribe-dev}`; macOS DMGs place the scripts under `Contents/Resources` and the helper under `Contents/MacOS`. `setup-claude-hooks.sh` also points Claude's `statusLine` at `dist/ai-hook-statusline.sh`. It shell-quotes both paths and recognizes its previous unquoted commands. Both installers register unmatched `SessionEnd` hooks whose fixed adapters drain the unused payload and emit `state_cleared` without starting an interpreter; this is the provider-owned exit boundary when shell integration is disabled or unavailable. macOS startup repair requires that exact adapter/event line, so a legacy Stop-only registration is upgraded instead of mistaken for a current install. Both installers take the install prefix from `--hook-source DIR`, which every caller passes (postinst, the macOS startup repair, `just setup-claude`/`setup-codex`); a relative directory is canonicalized, and the flag overrides `SCRIBE_INSTALL_PREFIX`, which in turn precedes the packaged locations.

`setup-codex-hooks.sh` enables `[features].hooks = true` where the table already stands: a `[features]` header in any spelling TOML allows (indentation, inner spaces, quoted key, trailing comment), root-level `features.x = …` dotted keys, or a one-line root `features = { … }`. It appends a `[features]` table only when none exists; a trailing `[features]`/`hooks = true` block that earlier versions appended beside another spelling is removed. Every table-header test in the script goes through one `section_header` helper, and table ends use a deliberately looser test so an unreadable header still ends the table before it. Every header check reads logical TOML lines: quoted strings, arrays and inline tables stay together, so examples inside a multiline `developer_instructions` value never become settings, hook registrations or trust entries. Unterminated delimiters and multiline hook settings the installer cannot decode for trust migration cause it to leave both files untouched, even without `tomllib`. Before either file is written the edited text is parsed back with `tomllib` where Python has it (3.11+): if the original parsed and the result does not parse, lacks `features.hooks = true`, or differs anywhere outside `[features]` and `[hooks]`, the installer prints which file it left untouched, writes nothing and exits non-zero. It removes the deprecated Codex hook feature alias when found, and writes Scribe entries to `~/.codex/hooks.json` unless an inline `[hooks]` config already exists; in that case it preserves inline form and migrates non-Scribe `hooks.json` entries into `config.toml`. Both installers preserve user handlers and group metadata. Claude replaces individual Scribe handlers. Codex updates its first compatible slot in place, discards obsolete duplicates, and appends a missing registration after all existing groups for that event. Only events Scribe manages are candidates for replacement. A handler is Scribe's only when its command is an adapter or retired script with at most one plain event name; wrappers and edits such as `stop&&notify` are the user's. The Codex installer edits nested `[[hooks.Event.hooks]]` blocks and `hooks = [{…}, …]` arrays inside `[[hooks.Event]]`, with or without `tomllib`, for every event Codex accepts, and keeps groups without handlers because Codex counts them in its positional trust keys. Migrating `hooks.json` keeps its `description` as a TOML comment. Any other hook layout, or a `hooks.json` migration it cannot represent, stops the install before either file changes. It adds matching `[hooks.state.…]` trusted-hash entries so Scribe command hooks are trusted immediately. It registers `SessionStart`, `SessionEnd`, `UserPromptSubmit`, `PermissionRequest`, `PreToolUse`, `PostToolUse`, and `Stop` hooks: **exactly one adapter invocation each**, because the `post_tool_use` and `stop` invocations carry the context-percent refresh that used to be a second `context` registration on the same event. Inside an invocation the adapter starts **at most one interpreter**: a single `python3` run reads the hook JSON once and prints the whole emit plan, one `<helper-event> <json-document>` line per `scribe-hook-helper` call, which the shell replays; only `session_end` starts none, and `dirname` is gone in favour of `${0%/*}`. Before event-specific planning, a non-null Codex `subagent` object drops the child event: thread-spawn agents inherit the root terminal's `SCRIBE_SESSION_ID`, so applying their transcript context or tool state would overwrite the foreground root meter. A Codex `Stop` therefore costs 5 execs with 1 interpreter start instead of 14 with 3 (see `specs/017-audit-findings-triage/baselines.md`), and the parse of the rollout transcript's 64 KiB tail is memoized in a 0600 `codex-context.json` keyed on the transcript's size and mtime, so the tool calls of one model turn re-derive nothing. The pre-consolidation `tool_processing` and `context` event names stay accepted with their old one-emit behaviour: a package upgrade replaces the adapter before the installer rewrites `~/.codex`. That rewrite refreshes the adapter hashes and carries a disabled Scribe registration forward. User state blocks stay in place. Only source migration or removing an obsolete slot changes their keys. Equal commands may have different trust decisions, so a hash match alone never grants trust.

Both installers use `write_text_if_changed` for config and generated skills. Each changed file is staged beside its resolved target, keeping links, permissions and CRLF. Dangling config links stop publication. A new file uses the umask. A rerun that changes nothing leaves mtime and inode untouched.

Codex uses the original source filenames in trust keys. The installer stages both files, then publishes `config.toml` before `hooks.json`. Updating or appending an adapter leaves user positions stable across either interruption. If `hooks.json` is missing, the recorded hash identifies Scribe's own disabled entry. Codex can also record a decision without a hash. That proves nothing about an older layout, so a Scribe hook disabled that way stays disabled. An older installer published `hooks.json` first, with its group prepended. If it was interrupted there, the hashes of the decisions show whether they still use the old positions. When obsolete slots must be removed, the installer compares the original and resulting positions and hashes on retry. Ambiguous decisions stop publication and identify the event and keys.

An inline migration removes the old JSON file only after writing TOML. For a linked file it empties `hooks` through the link and keeps metadata. A retry recognizes the migrated block before the generated Scribe entries. State header comments, comments inside mixed arrays and comments introducing the following table survive rewrites.

## Env Persistence

Encrypted on-disk persistence of per-terminal exported-env deltas across cold restart, gated by `terminal.env_persistence.enabled` and a one-shot OS-keystore preflight. Owned end-to-end by `crates/scribe-server/src/env_store/`.

The on-disk envelope is an AEAD-sealed MessagePack blob of the working `TerminalEnvDelta`; its 256-bit ChaCha20-Poly1305 data-encryption key (DEK) lives in the OS secret store, scoped by install flavor and the `(window_id, launch_id)` pair so stable and `scribe-dev` installs cannot collide. There is no plaintext fallback — keystore failure stops persistence and degrades the session's `EnvStatus` instead of writing unencrypted. See `specs/006-persist-terminal-env/` for the full design.

Q7 sanctions excluding `SHELL`, `ENV`, `ZDOTDIR`, `XDG_DATA_DIRS`, legacy `SCRIBE_AI_TAB`, and `SCRIBE_INTEGRATION_SCRIPT` from plain-tab capture too, preventing stale shell-startup or Scribe-integration controls from redirecting later launches. `SCRIBE_AI_TAB` is no longer injected, but remains excluded so an envelope written by an older build cannot revive it.

### Keystore Wrapper

 wraps the cross-platform `keyring` crate (macOS Keychain + Linux Secret Service) behind binary DEK get/set/delete primitives.

 returns the flavor-aware service name (`com.scribe.server` for stable, `com.scribe.dev.server` for dev) via .  formats the per-envelope account name `env-key-<window_id>-<launch_id>`. The DEK itself is a 32-byte  alias, generated by  from `chacha20poly1305::aead::OsRng`. , , and  use `keyring::Entry::{get_secret, set_secret, delete_credential}` — the binary secret API, not the UTF-8 `_password` variants — so the DEK never needs base64 round-tripping. All three are async wrappers around `tokio::task::spawn_blocking`; the underlying `keyring` API is synchronous and would otherwise stall the runtime on D-Bus / Keychain I/O.

 is the internal error enum. `keyring::Error::PlatformFailure` and `NoStorageAccess` carry boxed platform-specific errors with no machine-readable kind, so the `From<keyring::Error>` impl inspects the inner `Display` text for `"locked"`, `"dbus"`/`"secret service"`, and `"access"`/`"denied"` substrings to classify them — a deliberate trade-off against downcasting into `security-framework::Error` / `secret-service::Error`, which would double the platform surface for marginal precision.  maps `KeystoreError` to the wire-level  consumed by `ServerMessage::EnvPreflightResult`; `NotFound` collapses into `PreflightError::Unknown` because it is an internal lookup-failure signal with no actionable user message. `Unknown` is a struct variant (`{ reason }`), not a newtype: the enum is internally tagged with `#[serde(tag = "type")]`, under which a newtype variant wrapping a `String` cannot be encoded at all — every `EnvPreflightResult` carrying a reason failed to serialize and was dropped before it left the server, which stayed invisible while no client ever asked for a preflight.

 is the low-cost reachability probe invoked when the user toggles `terminal.env_persistence.enabled` ON, and again from the runtime fail-safe path after a `Degraded` transition. It performs a sentinel `set_secret` + `delete_credential` round-trip under the fixed account name `preflight` (held in ); both calls succeeding means the keystore is reachable, unlocked, and write-capable. Each call leaves no residual state on success — and the set being the gating success means a delete-failure is logged-and-ignored rather than promoted to an error, so a stale sentinel is the worst case. Wrapped in `tokio::task::spawn_blocking` for the same async-runtime reason as the DEK ops.

The user-triggered side is plumbed through the window dispatcher: `ClientMessage::EnvPreflight` is routed (alongside `CloseWindow`, `QuitAll`, and friends) into , whose arm calls . That handler awaits `keystore::preflight()` (the inner `spawn_blocking` keeps the dispatch loop unblocked), converts any error via , and replies with `ServerMessage::EnvPreflightResult { ok, error }`. No retry, throttle, or rate-limit is applied — the request is user-driven and infrequent. The standalone settings window has no registered window, so it sends the same message as the first and only frame on a fresh socket: [[crates/scribe-server/src/ipc_server.rs#is_transient_first_frame]] charges it to the transient pool and [[crates/scribe-server/src/ipc_server.rs#establish_local_first_frame]] answers it through the same handler without registering a window. Failures are logged at `warn` against `target: "scribe_server::ipc_server"`.

### Envelope Format

 owns the binary on-disk format: `version: u8 = 1` + 7 reserved zero bytes + 12-byte nonce + ChaCha20-Poly1305 ciphertext with the 16-byte Poly1305 tag appended.

The plaintext is `rmp_serde::to_vec_named` of `TerminalEnvDelta` — `BTreeMap`/`BTreeSet` give deterministic byte output for the same logical delta.  and  hold the version byte and the 20-byte header length used by both seal and open.

 generates a fresh random nonce per call via `ChaCha20Poly1305::generate_nonce(&mut OsRng)` — nonce reuse would compromise confidentiality and is the most important invariant in the file.  validates the version byte, slices out the nonce, AEAD-decrypts the trailing ciphertext (Poly1305 authenticates against any bit-flip in header, ciphertext, or tag), and `rmp_serde::from_slice` deserializes back into a `TerminalEnvDelta`.

 distinguishes `Truncated` (envelope shorter than `HEADER_LEN + 16`), `UnsupportedVersion(u8)` (the version byte does not match `ENVELOPE_VERSION`), `Aead` (Poly1305 auth failure — wrong key, corrupted bytes, or wrong nonce), and `Encode`/`Decode` wrappers for `rmp_serde` errors via `#[from]`. The opaque `Aead` variant deliberately does not distinguish wrong-key from tamper since AEAD MAC failures are indistinguishable to the caller anyway.

### Envelope Store

 is the on-disk envelope I/O layer — path layout, atomic write-temp + rename, file permissions, and the create / update / read / delete lifecycle. It is the only env_store file that talks to the filesystem.

Path layout is `<state_dir>/restore/env/<window_id>/<launch_id>.envz`, where `<state_dir>` comes from  (`dirs::state_dir()`, or the platform data dir — `~/Library/Application Support` on macOS, `%APPDATA%` on Windows — where XDG's `state_dir` is undefined, joined with the flavor slug from ; that fallback keeps state writable off-Linux, where `dirs::state_dir()` is `None` and every state consumer — restore, window state, env store, LAN trust stores, device-identity cert — would otherwise fail closed). This is the same flavor-aware root that backs 's `restore/` subtree, so `scribe` and `scribe-dev` installs cannot collide and the env tree lives alongside the existing window-state tree.  returns the per-window directory;  returns the per-launch file path; both return `StoreError::NoStateDir` when no state directory can be resolved.

The `<launch_id>` segment is a bare wire string, so [[crates/scribe-server/src/env_store/store.rs#checked_launch_id|checked_launch_id]] accepts only 1..=64 characters of `[A-Za-z0-9_-]`. Read, write, transfer staging, and delete all run it before any filesystem or keystore access, so an id such as `../x`, an absolute path, or an empty or over-long string fails with `StoreError::InvalidLaunchId` instead of leaving the per-window directory. Minted ids are hyphenated UUIDs and always pass.

[[crates/scribe-server/src/env_store/store.rs#LockedLaunch]] serializes operations on the same launch id across both window directories involved in a transfer. A save holds it from DEK lookup or creation through file replacement; a delete holds it from unlink through DEK removal. Restore and transfer staging take the same lock so the bytes and the key they read belong to the same save. Unrelated launches can do I/O concurrently.

Atomicity follows the same write-temp + `rename(2)` pattern as `scribe-client::restore_state`:  creates a `.<stem>.tmp.<pid>.<nanos>.<attempt>` sibling file with `O_CREAT | O_EXCL | mode=0o600`, writes the sealed bytes, and `fsync`s before returning the temp path so the caller can `rename` it atomically over the final path. The atomic-write helpers are duplicated intentionally (rather than cross-crate-imported from `scribe-client`) to keep server-only ownership of `env_store`. Permission constants `PRIVATE_DIR_MODE = 0o700` and `PRIVATE_FILE_MODE = 0o600` are enforced by  /  after each create. All blocking I/O is wrapped in `tokio::task::spawn_blocking` so the async runtime is not held by `fsync` or directory walks.

 idempotently creates `<state_dir>/restore/env/<window_id>/` and re-applies 0o700 on the leaf.  fetches the DEK via , `tokio::fs::read`s the file, and AEAD-opens it via  — returning `Ok(None)` on `ErrorKind::NotFound` since "no envelope yet" is a normal state and not an error.  is the get-or-create write path: it tries `get_dek`, generates and `set_dek`s a fresh key on `KeystoreError::NotFound`, seals the delta, writes it through the temp-file dance, and (on `rename` failure) deletes the orphaned temp before propagating the error. It is idempotent so the T015 persist scheduler can call it on every debounce tick without bookkeeping.  removes both the on-disk file and its DEK; missing entries are not errors, and a DEK delete failure is logged at warn rather than propagated since the user-visible state is the disk entry being gone.  sweeps a whole window's env dir on clean window close or feature-disable, calling `delete_envelope` per launch (so DEKs come along) and then best-effort removing the now-empty directory.

 wraps `io::Error`, `EnvelopeError`, and `KeystoreError` via `#[from]`, plus a `NoStateDir` variant for the state-dir lookup failure and `InvalidLaunchId` for an id the check above rejects. Callers (T015 / T017 / T019 / T035) match on it to decide between a `Degraded` `EnvStatus` transition (keystore errors) versus a hard server-internal log (filesystem or envelope errors).

### Per-Session Registry and Persist Scheduler

 is the in-memory runtime registry for env-store state. One `EnvStoreState` lives on the server-global state holder and is the single source of truth for per-session baseline, delta, status, and the persist scheduler.

The registry holds the post-rc , the live working , the per-session runtime , and one persist-scheduler mpsc sender per live session, all under a single inner `Mutex`.

The narrow API is intentional: every mutation routes through one of the `EnvStoreState` methods rather than letting callers reach into the inner maps.  writes a session's startup baseline and clears any prior delta (a re-baseline resets per-session state per `data-model.md::StartupBaseline`).  is the gate hook-ingress uses to decide whether to fold an `EnvChanged` event or drop it (events that arrive before the `baseline_ready: true` emit are meaningless and discarded at debug).  applies an  via `TerminalEnvDelta::apply_event` and returns `true` only when a delta now exists, which the persist scheduler uses to decide whether to arm its timer.  clones the working delta so the scheduler task can encrypt and write without holding the inner lock across I/O.  /  are the read/write pair for `EnvStatusState`; T015 / T036 are the only writers. `set_status` is transition-only: the new value is only broadcast when it actually differs from the previous one (a missing previous entry is treated as `Active`), so spurious same-value writes never produce duplicate client emits.

 mirrors the wire-level `EnvStatus` (`Active` ↔ `Degraded { reason }`) but is owned by the server crate so business logic does not import the protocol type — T015 / T036 translate to the wire form when emitting `ServerMessage::EnvStatus`. The `Degraded` reason is short and safe to surface in a tooltip per `research.md::R2.5`.

 returns a `tokio::sync::broadcast::Receiver<(SessionId, EnvStatusState)>` that fires whenever `set_status` observes a real transition. The IPC layer subscribes once at server startup via , which spawns the long-running task that drains the receiver, looks up the owning session's `client_writer` from the live-session registry (same pattern as `hook_ingress::lookup_client_writer`), converts the internal `EnvStatusState` to the wire form via `env_status_to_wire`, and sends `ServerMessage::EnvStatus { session_id, state }` to the client. The forwarder is fail-open: a missing live-session entry (session closed between transition and forward), a `RecvError::Lagged` (subscriber fell behind), and a `broadcast::send` with zero subscribers are all logged at `debug` against `target: "scribe_server::ipc_server"` and skipped — the current status is always recoverable via `get_status`, so a missed broadcast is informational only. The 64-slot ring buffer (`STATUS_BROADCAST_CAP`) comfortably absorbs any plausible per-session burst given the 100 ms persist debounce.

 is the entry point the  `EnvChanged` translation calls after every successful `fold_event`. On first call per session it lazily spawns a long-running  and stashes that task's sender, with a number identifying the task, in `EnvStoreInner::schedulers` keyed by `SessionId`; every subsequent call just sends a tick. Because the channel is unbounded and the receiver folds N ticks into one debounce-reset, bursts of `EnvChanged` events coalesce into one disk write — the `schedule_is_idempotent_per_session` unit test pins this single-entry invariant. The method takes `self: &Arc<Self>` because the spawned task needs to call back into `current_delta` and `set_status`, so callers (the server-global `AppState` holder) MUST wrap the registry in `Arc`.

 is the per-session debounce loop. It owns a `tokio::time::Instant` deadline that each tick (re)arms to `now + PERSIST_DEBOUNCE` (100 ms per `research.md::R1.4` — below human perception, tight enough that keystroke-paced edits land within ~one window). The loop uses a `biased` `tokio::select!` over `rx.recv()` and a `sleep_until(deadline)` branch gated by `deadline.is_some()`; the branch falls through to `pending()` when no deadline is set so the select stays parked between ticks instead of spinning. When the deadline fires, the task snapshots the current delta (skipping the write if it vanished — baseline re-recorded mid-flight) and calls . Success transitions `EnvStatusState` to `Active`; any error transitions to `Degraded { reason }` and leaves the existing envelope file untouched per FR-007 / FR-016 (no plaintext fallback — the file may still be the most recent good state). The task exits cleanly when `rx.recv()` returns `None`, which happens after the matching `schedulers` entry is removed.

 is called on the explicit close paths (`CloseSession` and `CloseWindow`), after the session leaves the live registry and before the envelope delete, and drops the baseline, delta, status, and scheduler entry in one lock-hold; dropping the scheduler entry drops its `Sender`, which closes the channel, which terminates the `persist_task`, so an armed debounce cannot write the envelope back after the delete. A write already in progress is not interrupted; see [[server#Env Persistence#Session end and late writes]] for what it does when it comes back, and for sessions that end on their own.  is the narrower variant used by the `terminal.env_persistence.enabled` `true → false` transition (T035) — it halts persistence without discarding the baseline + delta, so a fast re-enable can resume without re-capturing. Both paths are cancel-safe: the only way to keep a task alive is to keep its sender alive, and the only way to communicate is through the channel.

 is the 100 ms `Duration` constant — exposed `pub` so tests and the (future) T035 / T036 wiring can read the canonical value rather than redefining it.

### Session end and late writes

In-memory env state leaves with its session however the session ends, and an envelope write that outlives a close is taken back.

A session that ends on its own (its shell exits, its PTY reaches EOF) passes through no close, and its envelope is kept for a cold restart. [[crates/scribe-server/src/ipc_server.rs#retire_ended_env_sessions]] runs every 30 s: it lists the sessions the env store holds anything for, then asks the live registry, and calls [[crates/scribe-server/src/env_store/mod.rs#EnvStoreState#retire_session]] for each one that is no longer live. Retiring is flush-then-forget: the session's persist task is told to write at once whatever is still inside its debounce and then to forget the session itself, so the last change before `exit` reaches the kept envelope; a session with no persist task is forgotten directly. Before this, every such session kept its baseline (a copy of the shell's whole exported environment), delta, status and a parked task for the life of the server. It is a sweep, not a call from the exit funnel, so no way of ending a session has to remember it and state recorded by a hook event that raced the exit is found too. The order of the two reads matters: hook ingress records a session only once it has found it live, so "recorded, then not live" means ended, whereas the other order could retire a session created in between.

A write runs outside the registry lock, so its session can be closed or moved while it is in flight. Each persist task has a scheduler number, and [[crates/scribe-server/src/env_store/mod.rs#EnvStoreState#after_write]] asks under one lock-hold whether the task is still the session's scheduler. If it is, the status is recorded. If the scheduler was dropped (an explicit close, a workspace transfer, the feature switched off) the task records nothing, so a forgotten session never gets a status back, and deletes the envelope it just wrote, because whoever dropped the scheduler deleted that envelope or is about to. If a new scheduler already writes the same envelope (off and on again) the task deletes nothing and has that scheduler write again, so the newest delta is what is saved. A workspace transfer tells the env store where the session went ([[crates/scribe-server/src/env_store/mod.rs#EnvStoreState#rehome_session]]), and that is remembered while the session has no scheduler: a late write for a window the session has since been moved back to, with no environment change in between and so no scheduler to replace the old one, is not taken back. Deleting it left the session with no envelope until its next export. The task writes the current delta once more instead, since what landed may be older than the copy the move back staged, and stops. `CloseWindow` also calls [[crates/scribe-server/src/env_store/mod.rs#EnvStoreState#forget_window]], which covers sessions of the window that ended on their own a moment earlier and may still be writing into the directory the window sweep deletes.

The persist task takes the launch lock **before** checking its scheduler number or taking a delta, and keeps it through the verdict and any withdrawal. Even if a replacement scheduler appears after the old task decided to delete, the replacement save waits until both the file and key cleanup finish. A queued retirement forgets only its own scheduler. On disable, [[crates/scribe-server/src/ipc_server.rs#apply_env_persistence_transition]] queues an exclusive persistence permit for scheduler teardown and every window sweep. Scheduler creation and saves take shared permits, so a replacement cannot save halfway through the wipe. See [[server#Env Persistence#Runtime Enable/Disable Transitions]].

The persist tasks reach disk through a small `EnvelopeStore` seam whose only production implementation is the `store` module; tests substitute an in-memory one, which is what lets the debounce fire in a unit test.

Still open: a change inside the 100 ms debounce when a workspace transfer commits is not in the staged copy at the new window. It stays in memory and is written with the session's next change.

### Envelope Id Minting

Every create path mints the launch id that names the session's envelope, client-side, before the `CreateSession` frame leaves.

[[crates/scribe-common/src/ids.rs#new_launch_id|new_launch_id]] is the one mint. The GPUI client reaches it through the `LaunchBinding` it queues for each new tab or pane and forwards that binding's id as [[crates/scribe-client/src/ipc_bridge.rs#SessionLaunch|SessionLaunch]]`.launch_id`, so the binding a cold restart will persist and the envelope the session writes agree from the first frame; a replayed pane fills the same request from its saved `LaunchRecord` instead, which is why fresh and restored launches share one [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#create_session|create_session]]. `scribe-cli` and `scribe-test` mint one per `CreateSession` too. All three used to hardcode `None`, which left every GUI, CLI, and harness session unable to write an envelope at all — only a cold-restart replay ever carried an id — and made env persistence unobservable from the E2E harness.

[[crates/scribe-server/src/hook_ingress.rs#bootstrap_envelope_id|bootstrap_envelope_id]] covers what the client cannot: a session already live when id-minting shipped, and any future client that omits the field. On the first delta that would actually persist it mints an id under the live-sessions write lock and stores it on the `LiveSession`, re-checking the field under that lock so concurrent deltas agree on one id, and so the close path deletes the same envelope the scheduler wrote. It is gated on the session having a `StartupBaseline`: without one the fold is dropped anyway. A hot handoff carries any existing envelope id for later cleanup but does not transfer the baseline or scheduler. This is the T016 compromise closing — the old code logged the missing id and discarded the capture, so a session could never start persisting without being re-created.

### Close-Time Envelope Delete

Clean user-initiated closes delete the on-disk envelope and its keystore DEK; non-clean exits (child shell dies, PTY EOFs) preserve them so cold-restart restore stays available per FR-007.

Each  stashes its `env_window_id` and optional `env_envelope_id` at create time so the close path can route the delete after the `session_to_window` mapping has been torn down. The envelope id flows from `ClientMessage::CreateSession.env_envelope_id` →  →  → `LiveSession`, and is `Some` from creation for every client-issued launch now that all three create paths mint one. Hot handoff carries both coordinates into the successor so a later clean close still deletes the predecessor's envelope. Clients predating client-side minting leave the id `None`; the hook-ingress bootstrap fills it on the session's first persistable delta, so the close path still names the envelope the scheduler wrote.

 is the clean-close path. After removing the session from the live registry and tearing down its [[crates/scribe-server/src/pty_guard.rs#PtyGuard|PtyGuard]] (which SIGHUPs and reaps the child off-worker), it calls  with the stashed coordinates. The call is best-effort: `delete_envelope` is idempotent and swallows `NotFound`, so it is safe to call when the feature was off at create time (no envelope exists) or when the persist scheduler had not yet flushed a first write. Errors are logged at `warn` against `target: "scribe_server::ipc_server"` but never block the close.

 sweeps the whole window via  after destroying every session it owns. Same best-effort posture — a missing per-window directory is success.

`QuitAll` deliberately deletes nothing. A quit ends the clients while every session keeps running here, and each window's cold-restart snapshot survives the quit precisely so a later crash or reboot can replay those panes — a replay that asks for its saved env by the same launch id the envelope is filed under, and whose scrollback recovery ([[server#Server#Crash Recovery Dump]]) is keyed the same way. The earlier per-window pre-sweep in [[crates/scribe-server/src/ipc_server.rs#handle_quit_all]] silently broke env restore for every quit-then-crash sequence; its stated rationale ("clients follow up with `CloseWindow`") described a client that no longer exists, since the GPUI client's quit path flushes and exits without closing windows. Staleness is not a counter-argument: a fresh terminal mints a fresh launch id and reads no envelope, so a quit-surviving envelope can only ever reach the restored pane it belongs to, and the orphan GC below retires the ones no snapshot still names.

 — the path that runs when the child shell exits or the PTY EOFs — deliberately does NOT delete. A session that ended because the user typed `exit` is still eligible for cold-restart restore, so the envelope must remain on disk until the user issues a `CloseSession` themselves. Its in-memory state is retired by the sweep ([[server#Env Persistence#Session end and late writes]]).

### Orphaned Envelope GC

One startup sweep deletes envelopes that no window snapshot still names and that nothing has written for [[crates/scribe-server/src/env_store/gc.rs#ORPHAN_RETENTION|30 days]].

Client-side minting means every session writes an envelope, so any launch whose window never closed cleanly — a crash, a SIGKILL, a cold restart that replays under a fresh window id — leaves a file and a live keystore DEK behind forever. [[crates/scribe-server/src/env_store/gc.rs#sweep_orphaned_envelopes|sweep_orphaned_envelopes]] is spawned (never awaited) from `main` ahead of the accept loop, because a wedged secret service must not delay serving. Startup is also the only sound moment for it: mid-run, a window that has not yet flushed its snapshot is indistinguishable from an orphan.

[[crates/scribe-server/src/env_store/gc.rs#collect_orphans|collect_orphans]] does the whole scan inside one `spawn_blocking` and is pure over the filesystem, so a test can stage a tree and assert the exact selection without a keystore. It walks [[crates/scribe-server/src/env_store/store.rs#env_root|env_root]] and parses each `<window_id>` directory name, leaving foreign entries alone, and selects a `<launch_id>.envz` only when both gates open: the launch id appears in no `restore/windows/*.toml` snapshot, and the file's mtime is at least the retention old. The reference set is global across snapshots rather than matched per window, so an envelope whose launch was replayed under a fresh window id survives on the strength of the new window's snapshot. A snapshot the server cannot read or parse suppresses the entire sweep — deleting against an incomplete reference set is worse than deleting nothing, and the client drops unreadable snapshots on its own next cold start. Before deleting, [[crates/scribe-server/src/env_store/gc.rs#lock_old_envelope]] rechecks the mtime under the launch lock. A file saved after the scan survives with its key. Each still-old file takes its DEK with it, and emptied window directories are pruned with `remove_dir`, which by refusing a non-empty directory is its own guard against removing a window that still holds a live envelope.

### Cold-Restart Restore-Apply

Spawn-side resurrection of persisted env onto a freshly-created PTY by staging a per-spawn apply file in the target shell's dialect for a shell-specific post-startup consumer.

[[crates/scribe-server/src/session_manager.rs#SessionManager#create_session|create_session]] resolves the shell binary and its `ShellKind` first, then inspects `request.env_envelope_id`. When `Some`, it calls [[crates/scribe-server/src/session_manager.rs#prepare_restore_env_file|prepare_restore_env_file]] with the launch's `(window_id, session_id, envelope_id)` triple plus that kind; the resulting `Option<PathBuf>` is forwarded into [[crates/scribe-server/src/session_manager.rs#build_pty_options|build_pty_options]] which sets `SCRIBE_RESTORE_ENV_DELTA_FILE` in the PTY env when present. Detection must precede the render — both the file body and its extension are shell-specific — which is why the kind is resolved in `create_session` and passed down to `prepare_session_launch` rather than derived there. Handoff-restored sessions never reach this path because per `research.md::R3.5` the existing PTY's process keeps its env across handoff, so no apply is needed.

[[crates/scribe-server/src/session_manager.rs#prepare_restore_env_file|prepare_restore_env_file]] is the fail-safe shim around the env_store. It loads `terminal.env_persistence.enabled` from config (loading off the hot path is fine since this only runs on the cold-restart code path), calls [[crates/scribe-server/src/env_store/store.rs#read_envelope|read_envelope]] to fetch and decrypt the envelope, renders the resulting `TerminalEnvDelta` via [[crates/scribe-server/src/session_manager.rs#render_restore_env_source|render_restore_env_source]], and writes it to a 0o600 temp file under `$XDG_RUNTIME_DIR/<flavor>/env-apply/<session_id>-<pid>.<ext>`. Every failure mode (feature disabled, no envelope on disk, keystore unavailable, decrypt error, no `XDG_RUNTIME_DIR`, write failure) returns `None` with a warning log; the session still spawns with rc defaults per FR-016. The file is written by [[crates/scribe-server/src/session_manager.rs#stage_private_file|stage_private_file]], whose `tokio::spawn`ed defensive unlink, here after 60 seconds, protects against the shell never sourcing/removing the file.

#### Per-Shell Restore Rendering

The apply file is rendered per `ShellKind` because a single POSIX body restores correctly in bash and zsh only — fish has no `export`/`unset`, PowerShell has neither and different quoting, and nushell cannot source a runtime path at all.

[[crates/scribe-server/src/session_manager.rs#render_restore_env_source|render_restore_env_source]] selects the dialect and [[crates/scribe-server/src/session_manager.rs#restore_env_file_extension|restore_env_file_extension]] the extension. Bash/zsh (and `Unknown`) get `.sh` with `export NAME='value'` / `unset NAME`, single quotes escaped as the canonical `'\''` idiom. Fish gets `.fish` with `set -gx NAME 'value'` / `set -e NAME`; fish single quotes recognise only `\\` and `\'`, so backslashes are doubled before quotes are escaped. PowerShell gets `.ps1` with `${env:NAME} = 'value'` / `Remove-Item -LiteralPath 'env:NAME'`, quotes doubled — the extension is load-bearing, since dot-sourcing any other extension resolves as a native command and applies nothing without raising. Nushell gets `.json`: `source` is parse-time in nu and rejects a runtime path, so `scribe.nu` reads `{"added": {…}, "removed": […]}` with `from json` and feeds it to `load-env`/`hide-env` — the hand-rolled POSIX-line parser it replaced silently dropped `'\''` sequences and every multi-line value.

[[crates/scribe-server/src/session_manager.rs#is_assignable_env_name|is_assignable_env_name]] drops names that are not `[A-Za-z_][A-Za-z0-9_]*` from every dialect. `compgen -e` reports bash's exported functions as `BASH_FUNC_name%%` with a function body for a value; no shell can assign those by name, and rendering one would splice shell syntax into a file the shell then sources.

`tests_apply` pins the rendered text per dialect and `tests_apply_shells` round-trips a quote-bearing, multi-line, and backslash-bearing value through each real interpreter — reading the probes through the checked-in `tests/fixtures/restore-env-recorder.sh` child process, so the assertion covers export and not merely assignment. Text assertions alone cannot catch this finding class: the pwsh case additionally asserts that the same body under a `.sh` name applies nothing.

Round-tripping through real interpreters has to stay hermetic, because pwsh resolving that misnamed file as a native command hands the path to `xdg-open` and opened an editor window on whatever desktop ran `cargo test`. The test-only `desktop_isolation::seal_child` in `shell_integration.rs` therefore strips `DISPLAY`, `WAYLAND_DISPLAY`, and `DBUS_SESSION_BUS_ADDRESS` from every shell child a test spawns and puts the checked-in `crates/scribe-server/tests/fixtures/opener-stubs/` directory ahead of the inherited `PATH`, so the assertion still observes "applies nothing" without the fallback reaching a session. The scrub also drops `TERM_PROGRAM` and the `SCRIBE_*` live-session exports: a suite run from a terminal *inside* Scribe otherwise leaks them into the drivers, where `SCRIBE_ENV_PERSIST=0` (env persistence disabled in settings) makes the fish spawn gate return before installing any capture state and the emit tests see zero helper calls. A driver that needs one of these sets it explicitly after sealing, which overrides the removal.

[[crates/scribe-server/src/session_manager.rs#runtime_dir_for_env_apply|runtime_dir_for_env_apply]] computes the per-flavor staging directory under `$XDG_RUNTIME_DIR`; absence of that env var disables the apply path (the user-runtime tmpfs is the only sound location for ephemeral 0o600 secrets). The flavor segment matches [[crates/scribe-common/src/app.rs#AppIdentity#slug|AppIdentity::slug]] so stable and `scribe-dev` cannot collide on the same login user. [[crates/scribe-server/src/session_manager.rs#ensure_runtime_subdir|ensure_runtime_subdir]] creates the directory tree with `create_dir_all` and re-applies 0o700 on the leaf for idempotency. [[crates/scribe-server/src/session_manager.rs#write_private_owner_only|write_private_owner_only]] writes the body through `OpenOptions::mode(0o600)` and `fsync`s before returning so the integration script never races a partially-written file.

The shell integration scripts (under `dist/`) apply `$SCRIBE_RESTORE_ENV_DELTA_FILE` only after user startup files: bash does so at the tail of its rc-emulating init, while zsh and fish defer from their pre-rc bootstrap to a self-removing first-prompt hook. The initializer removes the apply file, captures the post-restore baseline, and runs before the recurring delta hook; rc-only exports therefore remain baseline state rather than entering the persisted delta. This satisfies FR-008: an rc-set value cannot mask the explicitly restored value. AI zsh/fish tabs keep the pre-rc guard and let their post-login server preamble consume the file instead.

### Runtime Enable/Disable Transitions

Disabling `terminal.env_persistence.enabled` stops new hooks at the file gate. The reload disarms timers and wipes saved envelopes without making later policy reloads wait for the keystore.

Startup seeds `last_enabled` from the applied config. Only [[crates/scribe-server/src/ipc_server.rs#apply_env_persistence_transition]] changes it afterwards, in the serialized reload pass. A start on the fail-closed fallback seeds `false` without knowing what the file said, so a disable made in the edit that broke it would never look like a change. [[crates/scribe-server/src/env_store/mod.rs#EnvStoreState#note_fallback_start]] records that, and the first config a file then states ([[crates/scribe-server/src/config.rs#CurrentConfig#get_stated]]) sweeps if it has the feature off. An empty or missing file states nothing: a local Hello applies its defaults at once on the fallback, and it may be a save in progress. The hook still reads the file on each event, so a disable stops new events even before a reload. After folding a delta, [[crates/scribe-server/src/env_store/mod.rs#EnvStoreState#schedule_persist]] takes a shared permit and checks `last_enabled` before creating or ticking a scheduler. A hook that passed the file gate before a wipe cannot recreate a deleted envelope while persistence remains disabled.

On `true → false`, the first poll of the sweep queues its exclusive permit before the config mutex is released. The rest can run in the background. The fair lock puts a later re-enable's schedulers behind the sweep, even when the first save is still waiting for the keystore. Sweeps never write the setting back, so an off-on-off sequence stays off. A disable while an earlier sweep is queued or at work queues none. That sweep goes round once more for it if it had already listed what to delete. A workspace move takes the shared permit for each envelope it copies ([[crates/scribe-server/src/env_store/mod.rs#EnvStoreState#saving_permit]]), so a sweep either finds the copy or comes first.

Under that permit [[crates/scribe-server/src/env_store/mod.rs#EnvStoreState#sweep_disabled]] drops all tracked schedulers, including those for recently ended sessions, and deletes every envelope under `restore/env/`, without following a link out of it. It goes by what is stored and not by what still runs: a first save stuck in the keystore can land after its window's last shell has ended, and a window whose last shell ended keeps its envelopes for a cold restart. Deletes are best-effort. In unit tests [[crates/scribe-server/src/env_store/store.rs#env_root]] is a temporary directory, so none can wipe the user's own. [[crates/scribe-server/src/env_store/mod.rs#EnvStoreState#drop_scheduler]] closes the channel without discarding the baseline or delta. [[crates/scribe-server/src/env_store/mod.rs#persist_task]] checks for a closed channel ahead of the deadline. On `false → true`, the next foldable event can arm persistence again.

After an enable, a new shell emits its baseline and [[crates/scribe-server/src/hook_ingress.rs#bootstrap_envelope_id]] mints a missing envelope id on its first foldable delta. A shell whose baseline was dropped needs to restart or reinitialize before its deltas can be folded.

An edit that never reaches a reload does not trigger teardown. The file gate alone cannot cancel an already armed timer or remove an existing envelope. A file-only enable cannot start a scheduler while the applied setting remains off.

Neither transition is signalled to a running shell, and no wire message exists to signal one. A shell live across a disable keeps emitting its baseline and per-prompt deltas byte-for-byte as before — the server drops them at the gate, so the disable is server-side only and costs the shell nothing it can observe. A shell live across a disable/re-enable round trip inside one server run resumes persisting on its next delta, since `drop_scheduler` keeps the baseline and working delta; the "restart or re-init required" semantic binds only the shell whose baseline emit was itself dropped. The shell-side gate is therefore exported at spawn — `SCRIBE_ENV_PERSIST`, see [[server#Shell Integration]] — and follows the value current at shell start, never changing under a shell that is already running. That is what makes "costs the shell nothing" true only for shells that outlived the flip: a shell *started* while the feature is off skips the whole snapshot/diff/fork path instead of running it for the server to discard.

## Mobile Session Observation

The session profile reuses authenticated remote listeners without claiming a window. Clients attach by session UUID, pull authoritative viewports and type through a session lease or, on a host that shares, with none.

[[crates/scribe-server/src/ipc_server/session_access.rs#serve]] is reached only
after the device approval gate, on either transport, independent
session-version negotiation, connection-cap admission and sever registration.
It never enters the window dispatcher, subscribes a desktop sink or resizes a PTY.
A sever signal cancels capture and blocked writes as well as idle reads.

[[crates/scribe-server/src/ipc_server/session_layout.rs#dispatch]] answers the
two picker requests the welcome's `layout` flag announces. `Layout` describes
every window holding a live session from the tree its own client last
reported: workspaces with their names and accents, each workspace's tabs with
the host's active one, and each tab's panes with their split ratios and
current grids. Ended sessions are dropped and the splits around them close up,
with the active tab re-indexed among the survivors; a window that never
reported a tree lists its sessions one tab each. `Previews` captures the
current screen of up to twelve named sessions with the same capture a read
uses, text only, with no attachment and no effect on control. A session that
ended or cannot be captured within a second is left out.

[[crates/scribe-server/src/ipc_server/session_project.rs#dispatch]] answers
the two project requests the welcome's `project` flag announces. Each names a
workspace, which gives a project root as it does for a desktop region; a
workspace outside any project, or a name that is no workspace, shows nothing.
A phone is the remote viewer that `specs/023-gh-ci-run-bar.md` and
`specs/024-beads-card-detail.md` describe: it reads the CI band and the
compact board, and gets no issue detail, no writes, no job trace and no
dismissal.

`Project` reads memory and starts nothing: the heads on show for the root
([[server#Server#Sessions#GitHub Actions Tracking#Shown heads]]) and
[[crates/scribe-server/src/beads_board.rs#BeadsBoardCache#summary]], which
reserves no refresh. A phone polls it every five seconds, so it must cost
nothing else, and it once did: it started a board read whenever the cache
had aged, four `bd` processes every half minute for as long as a session
was open. `Board` is the request that means someone is looking: it goes
through [[crates/scribe-server/src/beads_board.rs#BeadsBoardCache#lookup]]
as a window's request does and may start the one refresh.

The cache names each board it holds with a revision computed from its lanes
when it is read ([[crates/scribe-server/src/beads_board.rs#board_revision]]),
leaving out the time of the read. Both replies carry it, and a request that
already names it is sent no issues.

A refresh has one ending whoever started it:
[[crates/scribe-server/src/ipc_server.rs#spawn_beads_board_refresh]] sends
what was read to every local window on the root and to the connection that
asked, if its region still shows that root. The cache lets one read run at a
time, so a window that asked while another's was under way, a phone's or a second window's, was
answered with the old board and no read of its own. Until this was one
function a window's own refresh answered only that window.

Desktop window connections opt into full session-control inventories with
`SessionControlsReady`. Only opted-in participants receive them. An explicit
`ReclaimSession` requires current window membership and an eligible local owner
or window controller; revocation takes the input-handoff barrier and PTY writer
with a two-second acquisition deadline. A protected desktop paste retains the
handoff barrier across both bracket markers while yielding the writer between
chunks so terminal replies can flow.

[[crates/scribe-server/src/ipc_server/mobile_control.rs#dispatch]] accepts claims
only after a complete viewport response, under free-claim policy and with every
registered desktop participant opted in. Under request-and-grant policy a claim
raises one petition per session; the owning window's opted-in participants see
it in their inventory, and
[[crates/scribe-server/src/ipc_server/mobile_control.rs#decide_desktop]] applies
an eligible owner's or controller's decision under the same handoff and writer
serialization as a claim. A grant creates the lease; the phone adopts it on its
next status read. A denial or a 60-second lapse is reported to the requester
once. Withdrawal, detach and disconnect cancel the petition, and revocation
cancels it with the ownership it was raised against. Each input names the
attachment, connection-owned epoch and strictly increasing input sequence.
Authoritative terminal modes determine key encoding and optional Enter after
committed text. Writes recheck authority after obtaining the PTY writer; uncertain
writes are never resent automatically.

A successful mobile text, key or paste write acknowledges the current prompt
through [[crates/scribe-server/src/ipc_server.rs#dismiss_persisted_attention_state]],
just like desktop typing. The next session list no longer reports that wait or
approval. A newer agent state, errors, processing and background work survive.
Reading, scrolling and unsuccessful writes never acknowledge a prompt.

Viewport reads and accepted input renew a 15-second lease. Idle expiry preserves
partially received request frames and clears desktop notices. Detach, sever and
disconnect release only that connection's lease; a desktop's exclusive attach
([[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]])
and session moves revoke it. Revocation advances a generation checked after asynchronous
claim-policy reads, so a queued claim cannot resurrect revoked control. An
unmapped session with desktop sinks refuses claims until ownership is known.
Legacy focus events cannot override mobile focus.

One setting decides whether a phone needs that lease at all.
[[crates/scribe-server/src/ipc_server/remote.rs#RemoteControl#shares_input]] is true
under `SharingMode::FreeForAll`, and then
[[crates/scribe-server/src/ipc_server/mobile_control.rs#status]] reports
`shared` instead of offering a claim: an input naming epoch zero passes
[[crates/scribe-server/src/ipc_server/mobile_control.rs#admit]] under the PTY
writer when the setting still holds, its sequence is new for the attachment
and no lease exists, which is the gate desktop typing passes. Nothing is
taken: the desktop keeps typing, focus, clipboard and size, so a sharing
phone cannot resize. Sharing still requires every desktop in the session's
window to have opted into session controls, because showing who is connected
is what stands in for per-session consent; otherwise the status carries
`DesktopUpdateRequired` and input is refused with it. Claims are refused
while sharing, and asked again under the authority lock so one that waited
across the switch creates no lease.
[[crates/scribe-server/src/ipc_server/mobile_control.rs#sharing_changed]] runs
when a reload changes the mode: it revokes every lease and petition, so a
host that starts sharing is not locked out of its own session, and leaseless
input stops at the next write when sharing ends.

[[crates/scribe-server/src/ipc_server/session_access.rs#serve]] records each
connection in the remote control's device list with the session it has open,
and every attach, detach, arrival and departure tells all desktop windows.
[[crates/scribe-server/src/ipc_server/session_access.rs#connected_devices]]
adds the whole machine's list to each window's inventory with a role per
device (viewing, sharing, requesting or controlling), read from the session's
authority and the sharing setting. A device that only browses is listed
without a session, as is one whose session ended, from its next read. Only a
change to what is known about a device is sent.

A controller's explicit `Resize` reflows only its session through the shared
[[crates/scribe-server/src/ipc_server.rs#resize_term]] path and records the
current grid as the restore target. While that override holds, a desktop report
is recorded as the restore target before pacer admission, and any already paced,
shared-window or trailing apply passes through
[[crates/scribe-server/src/ipc_server.rs#desktop_resize_deferred]] instead of
reflowing. The restore clears paced state, so nothing newer can be held there.
A desktop report that finds no controller is applied and drops a restore target
that is still waiting ([[crates/scribe-server/src/session_control.rs#InputAuthority#defer_desktop_resize]]),
so a late restore never undoes a newer size.
[[crates/scribe-server/src/ipc_server/mobile_control.rs#after_control_change]]
runs after release, expiry, disconnect, reclaim, a desktop's `Hello` and session
moves; it restores that target with pacing bookkeeping and a repaint push. An
`AttachSessions` that ends the override instead takes the target in the step
that ends it, before its own resize, so its size is never overwritten by it.
Observer viewport changes never resize the host. OSC 52 writes
are dropped and reads receive empty replies while mobile control is active,
including replies to pending desktop requests. Clipboard replies and agent input
capture a generation before waiting and recheck it under the PTY writer. Desktop
input also carries the negotiated generation, so an intervening claim/release
cannot revive stale bytes. Legacy callers retain a server-side generation check.

One request/response at a time bounds each connection without enqueueing PTY
bytes. Reads and pixel pulls are paced to 20 per second to bound capture work;
an `Input` is dispatched as it arrives, because it costs one small PTY write
and a tick in front of it is typing latency. Registry guards are released before
waiting on session state; terminal locks are released before socket writes.
The observer refuses stale attachment IDs and legacy mutating messages. Capture
waits on a synchronization watch without holding terminal/image locks and cancels
on session exit or transport revocation. A five-second total capture deadline
bounds lock waits and an update that never finishes. Image-bearing sessions
refuse text-only reads; graphics-capable reads capture scene metadata under the
same image lock as the text grid. Pixel pulls read bounded slices of retained
canonical RGBA without copying whole images and refuse stale scene revisions.
[[crates/scribe-server/src/terminal_image_state.rs#PtyTerminalImageState#scene_revision]]
counts only committed reads that touched a definition, so a phone's fetched
pixels survive ordinary output. The Android UI drives explicit control and
input actions; these paths are verified on an emulator only.

## Remote Control

Another machine or a phone attaches to and controls a window over TCP, off by default and only once this machine has approved the device. The owning-side transport, authorization, takeover, flow control, and audit all live here.

The wire contract is  and design decisions are recorded in `specs/013-remote-window-control/` (research D1–D9). The listener is started, stopped, and rebound live off config — the server is NEVER restarted for this feature.

There are two transports and one protocol. Feature 013 listens on the machine's Tailscale addresses and feature 014 (`specs/014-lan-remote-control/`) on a trusted local network; each has its own switch, port, caps and sever registry ([[server#Remote Control#Per-Transport State]]). Whichever a device arrives on, it runs mutual TLS and the device-approval gate ([[server#Remote Control#Accept Path]]) and then the SAME `serve_connection` dispatch.

Tailscale was a protocol of its own until 2026-12-19: plain TCP, with the peer admitted if Tailscale's WhoIs put it on this machine's own account. Tailscale takes a tagged machine's account away, and tagging a server is ordinary (a Tailscale Service host must be tagged), so such a machine refused every device, its owner's phone included. Nothing local says who set a tagged machine up, and trusting whoever can reach the port would admit everyone a default tailnet policy lets through, which on a shared machine is other people. So Tailscale is now only a route: where to listen and which machines to offer in the picker. Who gets in is decided by the device approval, once, for both routes.

Feature 015 (`specs/015-multi-machine-sharing/`) moves the owning side beyond single-controller takeover: when the owner's `sharing_mode` permits it, multiple approved machines attach to ONE window at once (tmux/screen -x style), joining additively without displacing anyone (supersedes 013's FR-007 single-controller invariant). The three per-window maps and their fixed-order tri-lock collapse into one  entry per window; output fans out per participant and input authorization becomes mode-aware. The default `SingleController` mode keeps every 013/014 path byte-identical. See  for the participant-set model, and  (v3) for the wire delta.

### Listener Lifecycle

[[crates/scribe-server/src/ipc_server/remote.rs#RemoteControl]] is the shared handle threaded into the server state; [[crates/scribe-server/src/ipc_server/remote.rs#remote_supervisor]] owns the listeners and serializes every start, stop, and rebind through one task so config edits never overlap.

At startup the supervisor applies the current `[remote]` config (a no-op when disabled, the default). Each `ConfigReloaded` pokes it as soon as the file is applied, before the rest of the reload, which waits on the live registry, the Git watcher's worker and the keystore and must not keep a listener up that the same save switched off; it takes the config the server last applied (see [[server#Configuration#Current config]]) and reconciles each transport. For Tailscale, [[crates/scribe-server/src/ipc_server/remote.rs#RemoteControl#apply_tailnet]] enumerates the machine's tailnet bind addresses and reads the device identity, failing closed if either is unavailable, then [[crates/scribe-server/src/ipc_server/remote.rs#RemoteControl#start]] binds one `TcpListener` per address on `remote.port` and spawns an accept task each; disabling severs live connections and drops the sockets; a port or address change rebinds fresh while leaving live connections alone. The supervisor is spawned, not awaited, so a wedged tailscaled never delays local serving.

The same poke runs [[crates/scribe-server/src/ipc_server/remote.rs#RemoteControl#apply_lan]] against the `[remote.lan]` table and the trusted-network gate, starting, stopping, or rebinding the LAN listener independently through the same `start`. It runs first: it reads only this machine's interfaces, so a wedged tailscaled never delays taking LAN dormant. Both transports present one device identity, held by [[crates/scribe-server/src/ipc_server/remote.rs#RemoteRuntime]] and read from the keyring the first time either goes active.

#### Retry and network follow-up

Between reloads the supervisor is level-triggered. Each pass ([[crates/scribe-server/src/ipc_server/remote.rs#RemoteSupervision#pass]]) reports a `Reconcile` per transport and [[crates/scribe-server/src/ipc_server/remote_reconcile.rs#Schedule]] decides when that transport is looked at again without a reload.

A transport that is wanted and has no listener (tailscaled unreachable or without an address yet, no LAN address, every bind refused because the server being replaced still holds the port) is retried alone after 1 s, doubling to one look a minute, until it binds. Before this the single warning was the end of it: remote access switched on before Tailscale was up stayed unreachable until someone edited the config on the machine itself. The reason is logged as a warning once per cause and at debug level while it repeats.

Three rules keep the timer harmless. A missing device identity is never retried on a timer: reading it can raise a keyring unlock prompt and a first run seals a new key, so after one failure `RemoteRuntime` answers without touching the keyring until the next reload (a config change, or a trusted network added or removed). A timed pass reconciles only the transport that is due, so a settled listener is not touched and a settled Tailscale listener is not polled at all. A listener that bound some of its addresses counts as up for timed passes; only a reload binds the whole set again, as it always has.

While LAN access is on, the LAN transport is looked at every 15 s whether it is up or dormant, which replaces the separate network watcher: a roam off the trusted network takes it dormant, a roam onto one or a new address (DHCP renew, dock or undock) brings it up or rebinds it. The watcher compared one trust bit, so an address change on a still-trusted network left the listener and its mDNS advert on an address the machine no longer had, and it polled the interfaces on every server, LAN access on or off. A LAN pass whose every bind fails now also withdraws the advert and the peer view.

### Tailnet Identity

[[crates/scribe-server/src/tailnet.rs]] is a minimal hand-rolled Tailscale LocalAPI client (research D2). It is the ONLY component that talks to `tailscaled`, the GUI client never does, and it decides nothing about who may connect.

The daemon is reached by a plain HTTP/1.1 request over its Unix socket on Linux, or the sandboxed localhost TCP LocalAPI on macOS. One endpoint is consumed: [[crates/scribe-server/src/tailnet.rs#fetch_status]] reads `status` for this machine's own tailnet IPs and for the tailnet's machines. [[crates/scribe-server/src/tailnet.rs#bind_addresses]] is the listener's bind set (never a wildcard), and any LocalAPI failure fails closed: no addresses, so no listener. The local-only transient `GetRemoteEnv` reports only whether Tailscale was reachable, for the Settings → Remote panel (FR-015).

[[crates/scribe-server/src/tailnet.rs#map_peer]] decides what the connect picker is offered: every machine with an address, tagged servers and other people's machines included, since the machine dialed decides who it admits. Only the stand-ins Tailscale lists for people this machine is shared with are left out; they name no machine. The list was once this account's own untagged machines, which on a tagged machine is none and never included a tagged server.

The module no longer reads `whois`, user ids, tags or logins. The account a machine is signed in to was shown in settings and beside a controlling device's name; it is gone from both, because nothing decides on it and a tagged machine has only a placeholder to show.

### Accept Path

[[crates/scribe-server/src/ipc_server/remote.rs#remote_accept_loop]] hands each accepted stream, on either transport, to [[crates/scribe-server/src/ipc_server/remote.rs#handle_remote_client]]: mutual TLS, the bounded `LanHello` preamble, the device-approval gate, the exact version gate, and only then window data.

The [[crates/scribe-server/src/ipc_server/remote.rs#RemoteAccept]] context names the transport the listener is bound for, which selects whose caps and sever registry the connection is charged to, the prefix of its audit lines, and what the approval prompt calls the network. Nothing else differs, so a device approved on the local network attaches over Tailscale with the same key and no second prompt. The steps themselves are [[server#Remote Control#LAN Accept and Approval]].

Admission is layered so an unapproved peer cannot exhaust memory or slots (FR-013): the accept loop reserves its transport's pending-handshake permit (`REMOTE_PENDING_HANDSHAKE_CAP` or `LAN_PENDING_HANDSHAKE_CAP`, 64 each) the instant it accepts — before spawning any handler or reading a byte, the same shape the local pending pool uses ([[server#Startup#Local Admission]]) — and [[crates/scribe-server/src/ipc_server/remote.rs#read_preamble]] reads the preamble with the dialing side's own reader and cap, `scribe_remote_core::framing::read` under `bootstrap::PREAMBLE_LIMIT` (8 KiB, far below the shared 64 MiB frame cap), so an unapproved peer can never force a giant allocation and the two sides cannot disagree about the frame. The connection cap (8 per transport) refuses `Busy` after the preamble is read.

The disable race returns a typed refusal: the sever channel is registered BEFORE the dialer is admitted, re-checking the transport's `enabled` under the sever lock, so a connection that raced a live disable is refused `Disabled` rather than admitted and then silently dropped (FR-016). After admission the first-frame dispatch runs as a loop: an admitted connection may send a read-only `ListWindows` probe before its `Hello` and registers no window for it; every other non-`Hello` first frame still closes.

An admitted connection then runs the SAME `serve_connection` dispatch as a local client, distinguished only by its writer being a bounded remote queue and by carrying the device's advertised name so the accepted and disconnect audit lines can name it.

### Takeover and Control

 (`Local`, or `Remote` with the device's name) is tracked per participant in a window's  — feature 015's consolidated registry folding the three per-window maps and their tri-lock into one entry. A claim resolves through .

The claim mode is derived by  from `Hello.takeover`, the window's sharing mode, and local/remote origin. A takeover swaps the window's sole controller. With sharing off, a local no-takeover claim falls through to today's assign-different-window path and a remote no-takeover claim of a still-connected window yields `::LostControl`. With sharing on, a no-takeover claim naming a connected window is an additive share join from either transport (). The controller identity, the attached-sink set, and the `clipboard_gating` bit all live on the one `WindowShare` entry and move together under a single write-lock hold, so a near-simultaneous takeover burst still resolves to exactly one controller and no stale clipboard or policy state survives the swap (FR-014). A takeover captures the displaced writer(s) in `::Owned`'s `displaced` vec so  can send each `WindowTakenOver` after the lock is released — the sole previous owner in `SingleController`, or EVERY attached participant when a `takeover: true` ends an active share (FR-003). A `LostControl` outcome completes `Welcome` but leaves the current controller untouched and sends the reclaimant an immediate `WindowTakenOver` (never a silent seizure, FR-011).  records each transition.

### Control Authorization

Input authorization is enforced server-side, not merely signalled, and is mode-aware:  decides whether a connection's gated frame reaches the session, dropping it safely otherwise (FR-006/007/011).

The guard branches on the window share's mode, of which there are two. Under take control (`SingleController`) it is the legacy `Arc::ptr_eq` writer-identity test, so a displaced connection (still attached to the window's sessions for the moment before its sinks are taken out) is a no-op, byte-identical to feature 013. Under share (`FreeForAll`) any registered desktop may type, report a viewport, or create a fresh session. The server strips remote restore selectors before authorization. [[crates/scribe-server/src/workspace_manager.rs#WorkspaceManager#accepts_remote_session]] rejects a workspace belonging to another window before PTY launch and again at registration in case the workspace moved. Closing, focus and search stay with the local host or, if no host desktop is present, the oldest remaining remote desktop. The last remote leaving a remote-only window releases the registry entry without killing its sessions.

 applies the guard via  to every window-mutating or scrollback-reading frame (`KeyInput`, `Resize`, `CloseSession`, `CloseWindow`, `FocusChanged`, `SearchRequest`), and  applies it to `AttachSessions` so a displaced or unauthorized peer cannot re-steal the `PtyOutput` stream and clipboard-bridge routing by re-attaching. A local Unix-socket client is always its own window's controller, so the guard is a no-op locally; a `LostControl` reconnect never registered, so it fails the guard too, as intended.

### Sharing

Feature 015's owning-side sharing: when the owner's `sharing_mode` permits it, several approved machines attach to one window at once, and the roster, control state, and grid all live in that window's  (FR-001/002/004).

Design lives in `specs/015-multi-machine-sharing/`, which described three modes; the take-turns one was removed on 2026-12-18. The mode and its options are a snapshot, taken at each mutation, of the owner's `[remote]` keys: `sharing_mode` (`SingleController | FreeForAll`, with the retired `shared_single_typist` loading as the former), `control_acquisition` (`FreeClaim | RequestAndGrant`, which now governs only a phone taking control of a session), and `participant_limit` (`Option<u32>`, `None` = unlimited), all `#[serde(default)]` so an existing config loads take control. A remote no-takeover claim that the mode admits registers the joiner as a new participant with no existing participant disturbed; a join beyond `participant_limit` is refused as a lost-control landing naming the current controller, leaving the active share undisturbed.

A shared window has no control to pass: every participant types, so the roster carries no holder and there are no claim, request or grant frames. [[crates/scribe-server/src/ipc_server.rs#broadcast_share_roster]] pushes the full-state `ShareRoster` to every participant on each membership or mode change.

Each participant reports a separate viewport per attached session (FR-012). [[crates/scribe-server/src/ipc_server.rs#apply_authoritative_grid]] computes `min(rows)` × `min(cols)` for each pending session across only its reporters. A hover reattaching one pane cannot resize its siblings. A departing viewer marks just its reported sessions for regrowth. A change of sharing mode clears old reports, and a settled batch drops sessions that left the window.

[[crates/scribe-server/src/ipc_server.rs#apply_session_resize]] applies the resulting sizes through the same mobile override and PTY path as [[server#Sessions#Terminal Resize]]. Only reflowed sessions push a post-resize `SessionReplay` to their sinks.

A shared attach replays the current screen and reports its dimensions through the same minimum calculation. It neither imposes the joining viewer's size on other viewers nor invalidates their in-flight input generations. [[crates/scribe-server/src/ipc_server.rs#AuthoritativeGrid#arm_trailing_apply]] batches the first reports for 50 ms, then spaces batches at least 250 ms apart. Reports update the pending sizes without postponing [[crates/scribe-server/src/ipc_server.rs#await_viewport_batch]], so a continuous drag cannot starve the final reflow. One worker owns the batch through the last pane's replay, then schedules any reports that arrived during compression.

Changing any sharing key applies live over `ConfigReloaded` with no restart: [[crates/scribe-server/src/ipc_server.rs#reconcile_shares_for_mode_change]] rewrites active shares immediately. Switching to take control detaches every remote participant with `ShareEnded` and then the legacy `WindowTakenOver` displaced notice, in that order because a displaced desktop reads nothing after the second; switching to share makes everyone a typist; and [[crates/scribe-server/src/ipc_server/mobile_control.rs#sharing_changed]] ends every phone lease and request granted under the old setting. Only remote participants are detached, on a switch to take control and when a share ends with its owner (spec 015 FR-017). A second client of the owning machine that joined the share is the same user on the local socket, not a peer: it keeps the sinks it has and goes on showing those sessions, but it is not the controller, so it cannot type and the attach gate gives it no new sink. The visual E2E shared-pane rig relies on that, since its rendering client is such a joiner and scripts rewrite `config.toml` under it.

[[crates/scribe-server/src/ipc_server.rs#WindowShare#controller_participant]] names one desktop as the window's controller: in a shared window the local owner, and in a remote-only window the earliest remaining participant. A session's clipboard requests go to it when nobody is driving the session ([[server#Sessions#Clipboard Gating#Who a request goes to]]). Which window's share that is comes from [[crates/scribe-server/src/ipc_server.rs#session_route_window|session_route_window]], not from the window the PTY reader started under, so a session a workspace transfer or move re-homed prompts its new window instead of the one it left. Revoking a device or severing a transport ejects only the affected participant via the existing sever→detach path (), which detaches its sessions, drops it from the share, and — through  on the 013 remote-audit target — records the departure as `eject` (versus `leave` for a clean disconnect); the share continues for everyone else (FR-011/015, SC-007).

#### When the owning machine's view goes

A share the owning machine started ends when its client leaves. One a remote desktop started goes on without it, unless the owning machine quit Scribe or killed the window. A remote that loses the window is always told why.

Most windows here were opened by the owning machine's user and shared, and the share is theirs to end. A window a remote desktop created is different: it was in use before the owning machine opened a view of it ([[client#GPUI Overlays#Window Manager#Remote-created windows open here]]), so that view going away puts it back as it was. [[crates/scribe-server/src/ipc_server.rs#WindowShare#outlives_owner]] is the rule, and "started by" is who claimed the window when nobody held it, so it also covers a window left running here that a remote desktop picked up first. The share becomes the owning machine's once it takes sole control of the window, switches sharing off, or is left alone in it by the last remote. A remote taking a window over does not make it one a remote started.

| The owning machine | Window a remote desktop started | Its own window, shared |
|---|---|---|
| Kills the window, closes its last session, or moves its last workspace into another window | `ShareEnded { WindowClosed }`, `WindowTakenOver`; the sessions end, or go on in the other window | The same |
| Quits Scribe | `ShareEnded { OwnerClosed }`, `WindowTakenOver`; sessions go on, unheld | The same |
| Its client crashes, is updated, or drops | `ShareRoster` without it; the remote goes on and controls the window | As for quitting |
| Switches sharing off | `ShareEnded { ModeChangedToSingleController }`, `WindowTakenOver`; the owning machine holds it | The same |

After either pair of frames nothing of the remote is left on the window: no place in the share, no sink, no mirror feed ([[crates/scribe-server/src/ipc_server.rs#end_share_for]]). [[crates/scribe-server/src/ipc_server.rs#take_for_close]] checks the closing writer and session ownership again under the same registry guards as removal. A close overtaken by a transfer or takeover cannot remove the new controller or its sessions. Removing the last session or killing the window detaches the other remotes before teardown. Killing a window also retires the share and notifies other local views, so their pending creates cannot repopulate it. Moving its last workspace away tells them in place of the `WindowClosed` a second client on this machine gets. They used to be sent only each session's exit, and a remote window closes itself on its last one, so it vanished without a word. [[crates/scribe-server/src/ipc_server.rs#handle_quit_all]] marks every share the owning machine is in to end with its client, and asks only this machine's clients to exit: a remote desktop alone in a window keeps it, where it used to be told to quit as if it were part of this machine's app.

An owning machine that comes back with a plain claim naming a shared window that only remotes are in, which is what a restore or a redial sends, joins it and is still told of its other windows. It is the one it left running this way, or its own that a remote took over before sharing was switched on. Any other plain local claim of a connected window gets a different one, and that is what this one got before, an empty window beside the real one.

#### A remote never displaces a shared window

While this machine shares, another machine's claim joins however it asks. Only take control lets a remote take a window, and the owning machine can always take its own back.

[[crates/scribe-server/src/ipc_server.rs#claim_mode_for]] resolves a remote `Hello` carrying `takeover` as a join when the mode is share. The client sends `takeover` from the displaced banner's reclaim, and the one banner a sharing host raises is the refusal of a share already at its participant limit: without this rule that joiner's Enter would have taken the window from everyone in it. Under take control the same claim is the takeover it says it is.

The owning machine taking its window back always leaves a single-controller share, even while the config says share. [[crates/scribe-server/src/ipc_server.rs#register_additive_join]] refuses a join into such a share as lost-control. It used to add the joiner: the remote was welcomed with a participant id, but a single-controller share's only member is its controller, so every membership check disowned it and its client waited on answers that never came. The banner is the honest state; the remote gets back in once the share is rebuilt in the sharing mode, by the owner's window reconnecting or a mode change. Its own reclaim resolves to a join again and is refused the same way.

#### Local Additive Join

A share belongs to the window, not to the transport a participant reached it over: with sharing on, a *local* second process that explicitly names a connected window and sets join intent attaches additively, exactly as a remote peer does.

Feature 015 gated `::ShareJoin` on a remote transport, so on one machine a shared window still admitted only its owner — a second local client asking for that window was handed an empty window of its own instead.  now selects `ShareJoin` for a local transport only when `Hello.join_window` is true and `sharing_mode` is not `SingleController`. A normal restore may also name a connected window, so the id alone is not intent. Local claims without the bit use `LocalPlain`, except for a window only remote desktops are left in ([[server#Remote Control#Sharing#When the owning machine's view goes]]); remote join, reconnect, and takeover selection is unchanged.

The consequence that matters is two attached sinks on one session: the share admits any participant in a shared mode, so `AttachSessions` adds the joiner's sink to the set additively instead of replacing the incumbent's, and both processes receive the same `PtyOutput`. That is what the visual E2E shared-pane rig runs on (): `scribe-test` keeps observing the very pane the GPUI client renders.

### Flow Control

EVERY connection's writer is an `OutputSink` handle on a bounded output queue (`OUTPUT_QUEUE_PTY_BYTES`, 4 MiB) drained by a dedicated task, so no stalled consumer can block the server's authoritative Term or other clients (research D5, PR-004).

Feature 013 interposed the queue on remote connections only; local Unix-socket clients kept writing inline from the fan-out path. That left the whole class open on the loopback side: a SIGSTOP'd or merely slow local client filled its socket buffer, `pty_reader_task` wedged on the write, the PTY back-pressured, and because the `Term` is shared every other viewer of that session froze with it. `handle_client` now builds the same queue and drain task the remote paths do, so the reader never awaits a socket — local or remote — inline.

Feature 015 fans that per-connection queue out per participant: a session's `client_writer` holds an `AttachedSinks` set (one sink in `SingleController`, N in a shared window) whose membership is maintained by `Arc::ptr_eq`, and `send_to_client` iterates the set so one `PtyOutput` frame reaches every attached participant, each buffered on its OWN queue. A slow participant's overflow, backlog-drop, and resync are therefore confined to its own queue — the session, the owning machine, and the other participants are never slowed (FR-009, SC-004).

`AttachedSinks` sits behind a **std** mutex, not a Tokio one. Every operation on it — buffer append, enqueue, membership edit — is non-blocking, so the compiler now rejects any attempt to hold the per-session set across a sink await. The prior Tokio mutex was held across the inline local write, which is how one stalled client could serialize the whole session's fan-out. A connection's own writer handle, `SharedWriter`, has no lock at all: it is an `Arc` of [[crates/scribe-server/src/ipc_server/output.rs#ClientSink]], sending through it is a synchronous enqueue, and the `Arc`'s pointer is the connection's identity. That handle is the only one kept per connection: a session's sink set and a window share's participant each hold it and nothing beside it. A table that outlives a connection, the agent API's pending actions, names it by [[crates/scribe-server/src/ipc_server/output.rs#ClientSink#key]], which no later connection is given, where it once used the pointer as a number.

[[crates/scribe-server/src/ipc_server/output.rs#drop_pty_backlog]] drops that connection's incremental output and marks affected sessions for replacement. Takeover, exit, workspace and disconnect messages remain ordered. [[crates/scribe-server/src/ipc_server/output.rs#output_queue_drain]] drains a finite prefix before each repair so a busy sibling cannot starve it. A write failure or permanent overflow wakes the read loop to detach the participant.

The queue, the sink set and their policies live in the `ipc_server/output.rs` child module with private fields. The queue's byte and frame accounting, its dirty-session sets and the sink state machine cannot be edited from the rest of the server, which goes through methods: [[crates/scribe-server/src/ipc_server/output.rs#AttachedSinks#begin_repair]] and [[crates/scribe-server/src/ipc_server/output.rs#AttachedSinks#queue_repair]] for a repair, [[crates/scribe-server/src/ipc_server/output.rs#AttachedSinks#deliver_to]] for a reply meant for one sink, and [[crates/scribe-server/src/ipc_server/output.rs#OutputSink#failed]] for the read loop's wake-up. The tests that assert on queue internals sit in that module too.

The remote transports (the two listeners, their sever registries, the supervisor, the accept loop and the approval gate) live in the `ipc_server/remote.rs` child module. It was moved there unchanged, so its boundary is weaker than the output module's: the rest of the server and the inline tests still reach a number of its fields and methods, each now marked `pub(super)` where it used to be reachable by default. It calls back into the parent for the shared dispatch ([[crates/scribe-server/src/ipc_server.rs#serve_connection]]), sends and share reconciliation.

[[crates/scribe-server/src/ipc_server.rs#repair_session]] serializes replacements with attach and resize. It buffers only the affected sinks and waits for any PTY read already forwarded to reach the Term before snapshotting. After compression it enqueues the replacement, then releases only commits newer than the snapshot and metadata the snapshot cannot reproduce. A second overflow schedules another repair. A shed image delta also requires a fresh canonical scene.

Beyond that per-`PtyOutput` overflow, the queue also bounds its TOTAL footprint so a stalled consumer cannot grow unbounded on the `Keep` (control/replay) frames the `PtyOutput` cap does not govern: `enforce_queue_ceiling` caps total queued bytes (`OUTPUT_QUEUE_TOTAL_BYTES`, 16 MiB) and frame count (`OUTPUT_QUEUE_MAX_FRAMES`) with a shed-then-close policy. It sheds droppable session backlog first and closes only when ordinary control traffic still cannot fit (FR-013); reconnect is not a recovery for a replay that deterministically exceeds the same ceiling.

Combined terminal-image replay therefore preflights the whole atomic burst against each sink's remaining Keep budget. If the canonical scene fits after droppable backlog is ignored, it stays non-droppable and is queued whole. If it does not fit, the sink receives the truthful two-record empty-scene `Begin`/`Commit` instead, with a typed `quota_exceeded` replay rejection on `Begin`; the pane drops stale placements, renders the existing localized diagnostic beside the application's text fallback, clears its replay debt, and keeps the connection alive. `drop_pty_backlog` still deliberately cannot remove Keep frames, and `enforce_queue_ceiling` still closes an already-over-ceiling Keep queue — the image path avoids constructing that impossible queue in the first place.

[[crates/scribe-server/src/ipc_server/remote.rs#enable_tcp_keepalive]] starts probing an idle TCP connection after 60 s and repeats every 15 s. The OS decides how many unanswered probes end the connection. Independently, [[crates/scribe-server/src/ipc_server.rs#REMOTE_IDLE_READ_TIMEOUT]] limits each remote frame read to 30 minutes, including before `Hello`. Watching output without sending frames can reach this limit even on a healthy network.

When a sleeping laptop loses its connection, [[crates/scribe-server/src/ipc_server.rs#detach_client_window]] removes its sinks and viewport reports. Remaining participants can regain space. Keepalive releases abandoned connections. The [[client#Remote Control#Reconnect State Machine|remote desktop supervisor]] checks the application connection and handles recovery on wake.

### Remote input scheduling

A remote desktop's [[server#Sessions#Input lanes]] are exact or the connection ends, where a local window's lose only what does not fit. A stalled PTY does not block other panes or the window's link probes.

The connection admits at most 1024 input jobs and 8 MiB of paste text, counting active jobs. Overflow closes the stream instead of dropping a command prefix. Before starting a write the server checks attachment and ownership, then rechecks control and generation on each writable attempt. No window registry lock spans a blocked write. Disconnect cancels unstarted jobs. An already started transaction retains its handoff guard through the final byte, including a bracketed paste's end marker, unless the session ends. Input never retries on another connection.

### Disable and Sever

Turning `remote.enabled` off must sever within 2 s (FR-016).  stops accepting, then  fires every live connection's sever channel; each connection best-effort-sends `RemoteDisconnect { reason: Disabled }` under a bounded write timeout and closes.

`enabled` changes under the same lock that drains connections, so a connection accepted mid-disable cannot escape the sever. The host keeps its sessions. A delivered `RemoteDisconnect` lets the client distinguish a policy decision from a lost connection. A bulk `severed` audit line records the event.

The sever channel carries a reason, which [[crates/scribe-server/src/ipc_server/session_access.rs#serve]] sends a phone as `Shutdown`: `Disabled` for a transport turned off, `AccessRevoked` for a removed device, and `NotReady` when the LAN goes dormant while still enabled, since approval survives a lost network and the phone may redial. A revoke whose pin removal fails sends `Disabled`, which also stops the redial.

### Per-Transport State

Feature 014 (analysis C4/S1) split 013's single-transport `RemoteControl` into independent per-transport state so neither transport can disable, sever, or starve the other, and a per-device revoke can target exactly one device's connections.

Each transport (tailnet, LAN) owns a [[crates/scribe-server/src/ipc_server/remote.rs#TransportControl]] carrying its own `enabled` flag, connection-cap semaphore, pending-handshake-cap semaphore, and sever registry; `RemoteControl` holds `tailnet` and `lan` instances plus a shared connection-id allocator. The tailnet caps are `REMOTE_CONNECTION_CAP` 8 / `REMOTE_PENDING_HANDSHAKE_CAP` 64; the LAN transport has its OWN `LAN_CONNECTION_CAP` (8) / `LAN_PENDING_HANDSHAKE_CAP` (64), so a flood of dialers on one cannot exhaust the other's admission. [[crates/scribe-server/src/ipc_server/remote.rs#RemoteControl#register_connection]] takes the transport and the pinned `device_id`, and its disable-race check reads that transport's `enabled` under the same lock the sever drains under — so tailnet behavior is byte-identical.

The `SeverRegistry` keeps a secondary `device_id → {connection ids}` index, populated for every remote connection, so a per-device revoke severs just that device's connections while every other connection and all owning sessions are untouched (FR-010). [[crates/scribe-server/src/ipc_server/remote.rs#RemoteControl#sever_device_connections]] is the per-device revoke consumer and drains BOTH transports: a device is approved once for both, so a revoke that reached only the local network would revoke nothing while the device is away from it. `sever_all_connections` still severs one whole transport on disable or dormancy (FR-012).

### LAN Identity and TLS

The LAN link uses mutual TLS 1.3 and a per-install device identity. Desktop key storage stays in `lan::identity`; [[crates/scribe-remote-core/src/tls.rs#LanTls]] owns the shared verifier and receives certificate/key material from callers.

The verifier checks TLS signatures and classifies known versus first-seen keys.
Owning-side device approval remains a server policy decision. The mobile dialer
also compares the actual server SPKI against its saved host pin before sending a
session preamble, returning a fingerprint confirmation or changed-host error
instead of silently trusting a newly presented key.

 is a self-signed Ed25519 X.509 cert whose  is `SHA-256(SubjectPublicKeyInfo)` — the 32-byte trust anchor and mDNS TXT `id`, stable across a cert re-mint.  generates it once, the first time either transport is enabled or a dial needs it, sealing the private key in the OS keyring (never plaintext on disk);  and  derive the word-list SAS shown on the approval prompt and in Settings (research D8). A headless machine with no keyring cannot be an owning-side host on either transport in v1 (fails closed).

The CONNECTING side is a spawned `scribe-client` process — a DIFFERENT binary from the `scribe-server` that sealed the key — so it does NOT read the keyring itself.  serves this machine's own identity (public cert + sealed key via ) over the local-socket-only  first frame, and the client rebuilds it with  (re-deriving the same `device_id` from the key's SPKI, no keyring touched). This exists because macOS's `keyring` `apple-native` backend uses the legacy `SecKeychain` API, whose per-item ACL trusts only the CREATING binary; the different client binary is denied (errSecInteractionNotAllowed) with no usable prompt, so a direct client-side keyring read fails closed before any TCP. Routing through the server (the sole keychain accessor) is cross-platform — used on all OSes — and needs no entitlements, signing, or FFI. The handler mints on first use (`load_or_generate`), and the reply is refused over any remote transport exactly like `GetLanEnv` (see ).

 builds the `tokio-rustls` mutual-TLS config — both peers present and verify certs — and  /  run the async handshake. The  fills BOTH rustls verifier roles: it classifies a handshaking peer's  against the live trusted-device store as  `Known` (verified) or unknown (pending TOFU, deferred to the app-layer approval gate) and — critically — still delegates the handshake-signature check to `rustls::crypto::verify_tls1{2,3}_signature`, so a peer lacking the private key hard-fails (research D3/D4). The pin check is a synchronous non-blocking store lookup via the  trait (adapted by ), so every approve/revoke is visible on the next handshake with no rebind. A `Known` verdict is a handshake-time snapshot, and a connection can sit between its handshake and its preamble for seconds, in no sever registry. So [[crates/scribe-server/src/ipc_server/remote.rs#register_admitted]] registers the connection and then asks the same pin set again (`LanTls::is_pinned`), refusing `Declined` if the pin was removed in between: revoke removes the pin and then severs what is registered, admission registers and then checks the pin, so one side always sees the other.

### LAN Discovery and Network Trust

The LAN surface is dormant unless LAN access is enabled AND the machine is on a network the user marked trusted — a defense-in-depth activation gate (research D5), not authentication.  runs mDNS and  is the gate.

 advertises `_scribe._tcp.local.` (port in the SRV record; `id`/`protovers`/`host` in TXT) via  and browses peers via , exposing a deduped, subnet-filtered view through a  the supervisor publishes for the local-only `ListLanPeers` handler. Advertising stops (mDNS goodbye) on disable, on leaving a trusted network, or on shutdown.

 reads the physical-LAN  (default-gateway MAC as the primary anchor plus subnet, via `netdev`), failing closed on a zero/unresolved gateway MAC, no default route, or a VPN-tunnel default route.  persists the trusted networks and answers "am I on a trusted network?" () plus add/remove/list;  is what  consults each reload.  The supervisor takes that same snapshot every 15 s while LAN access is on ([[server#Remote Control#Listener Lifecycle#Retry and network follow-up]]), so a roam onto an untrusted network goes dormant promptly without a config edit (FR-018, analysis C5).

### LAN Accept and Approval

The sequence every remote connection runs, named for the transport it was built for: TLS → `LanHello` → the device-approval gate → the version gate → the SAME `serve_connection` dispatch.

[[crates/scribe-server/src/ipc_server/remote.rs#RemoteControl#apply_lan]] binds the LAN listener only while enabled and on a trusted network, one listener per physical-LAN address; going dormant or disabling calls [[crates/scribe-server/src/ipc_server/remote.rs#RemoteControl#deactivate_lan]], which aborts the accept tasks, severs live LAN connections, and stops advertising. The Tailscale listener needs no trusted network: a tailnet address is reachable only through Tailscale, wherever the machine is.

[[crates/scribe-server/src/ipc_server/remote.rs#handle_remote_client]] gives mutual TLS and [[crates/scribe-server/src/ipc_server/remote.rs#read_preamble]] separate ten-second deadlines. A stalled handshake cannot retain a pending slot indefinitely. The remaining steps are [[crates/scribe-server/src/ipc_server/remote.rs#approval_gate]] for the trust decision, the exact protocol-version gate, the transport's connection cap, the sever channel recorded under the `device_id` index (re-checking the disable race), and finally the encrypted stream handed to `serve_connection` with a bounded remote queue and a `Remote(device label)` controller. Every refusal goes through [[crates/scribe-server/src/ipc_server/remote.rs#Refusal]], which writes the typed `LanApprovalResult` and the audit line together; a desktop refused for its version is also told both versions and which side to update.

`approval_gate` is the trust decision (contract step 4): a pinned device proceeds immediately, whichever transport it was approved on; an unknown device reserves a bounded, counted hold (so unapproved dialers cannot occupy admission indefinitely), is told `LanApprovalPending`, and raises the prompt on the owning machine's own local clients. The owning user's `LanApprovalDecision` resolves the hold; on approve the pin is written and the connection proceeds — revealing NO window or session data until then (SEC-001). The prompt names the network the device arrived on ([[crates/scribe-server/src/ipc_server/remote.rs#arrival_network]]): the trusted network's label, or "Tailscale", where the approval is tied to no network record.

Once the hold ends, by a decision or by its timeout, [[crates/scribe-server/src/ipc_server/remote.rs#push_lan_approval_dismiss]] withdraws the prompt from every local window that advertised `Hello.lan_approval_dismiss`, so one answer does not leave the other windows asking. A window from an older build is skipped rather than sent a frame it cannot decode. A dialer that leaves while held is not noticed until the timeout.

The dialer waits a little longer than the hold lasts (`APPROVAL_WAIT` in `crates/scribe-remote-core/src/client.rs`, against the server's two-minute `APPROVAL_TIMEOUT`). With the two equal the dialer's clock, started first, ran out just before the refusal arrived, and a prompt nobody answered reached the phone as "connection timed out" instead of as not approved.

### LAN Trust Management

The trusted-device and trusted-network stores are managed through local-only dispatch handlers the connecting client and Settings call on their OWN server; the GUI never touches the trust stores or the remote TLS stream directly.

Both stores load fail-closed: a file that is missing is an empty store, and a file that is there but cannot be read (an I/O error, a parse error, another store version or owner) is also an empty store, so nobody is trusted. The second case is remembered. [[crates/scribe-server/src/lan/trust.rs#TrustedDevicesStore]] and [[crates/scribe-server/src/lan/network.rs#TrustedNetworksStore]] then refuse every write with their `Unreadable` error and leave the file exactly as it is, because the next approval would otherwise replace a file nobody read with a one-record document. The warning logged at load names the file; repairing it or moving it away and restarting the server restores persistence.

Both are written by one routine, [[crates/scribe-server/src/lan/private_store.rs#write_toml_atomic]]: the whole document to an owner-only temporary file, synced, then renamed over the store. Their reads stay separate; each is twenty lines over its own document and error type, and sharing them would need a trait for two stores that have never changed together.

[[crates/scribe-server/src/ipc_server/remote.rs#RemoteControl#new]] loads both from the state directory. Tests build the handle with `RemoteControl::in_memory`, whose stores have no file behind them, so no test reads the trust files of whoever runs it and an approval in a test is refused instead of written there.

, , , , , and  answer the  from this machine's own view — refused over any remote transport, like 013's `ListRemotePeers`. Add-current-network fingerprints the physical LAN or explains why it cannot (); revoke calls , which drops the pin and severs only that device's live connection through the `device_id` index (FR-010). The owning-side approval decision arrives as , which resolves the matching pending hold. `AddCurrentNetworkTrusted` / `RemoveTrustedNetwork` mutate through  /  and poke a reload so  re-evaluates activation (removing the current network goes dormant).

### Audit Log

Every remote lifecycle event is a structured server-log line on the remote-audit tracing target (research D9, FR-017): `accepted`, `refused`, `disconnect`, and the bulk `severed` / `dormant`.

The prefix is the transport, `remote:` for Tailscale and `lan:` for the local network ([[crates/scribe-server/src/ipc_server/remote.rs#Transport#audit]]), and the fields are the same on both because both admit a device the same way: `accepted device=<name> id=<short> window=<id>`, `disconnect device=<name> window=<id>`, `refused device=<name> reason=<token>`, and the decision lines `approved`, `declined` and `revoked`. [[crates/scribe-server/src/ipc_server/remote.rs#audit_refusal]] maps each `LanRefusal` to its token (`declined` / `not-trusted-network` / `disabled` / `version` / `busy`), the same taxonomy the wire uses. There is no dedicated audit UI in v1; the server log is the record.

Disabling Tailscale access logs one `remote: severed reason=disabled`; the LAN transport's counterpart is `lan: dormant reason=<network-untrusted|disabled>`. The Tailscale lines once named a peer and its account (`peer=… user=…`) and refused with `unauthorized` or `identity-unavailable`; those went with the account rule.

### Handoff Interaction

A server upgrade preserves PTYs but does not transfer active remote TCP connections, membership or listener bindings.

[[crates/scribe-server/src/ipc_server/remote.rs#remote_supervisor]] rebuilds the LAN and Tailscale listeners from the host's configuration, device identity and trust stores. The old streams end when the predecessor exits. Established desktops reconnect to the replacement listener and reattach surviving sessions, subject to device approval and the version check.
