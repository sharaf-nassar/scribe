# Test Harness

Scribe tests combine server-focused functional checks with GPUI headless and
visual end-to-end coverage for the rebuilt client.

## Mobile Input Authority

The per-session authority model grants a single expiring mobile lease without changing window ownership. A stale holder, stale epoch or disconnected predecessor cannot revoke, renew or inherit a later holder's rights.

`crates/scribe-server/src/session_control.rs` tests explicit claims, same-holder
renewal, transfer to another connection, expiry and owner revocation with a
controlled monotonic clock. Desktop key input and authorized agent input now
recheck the additional gate after acquiring the PTY write lock. A queued-input
regression proves that an intervening claim prevents previously queued bytes
from reaching the PTY even after a full claim/release cycle, and an agent test
proves policy allowance cannot bypass the gate.
Desktop capability/reclaim tests verify opt-in inventories, cross-window refusal,
and explicit owner reclaim. Client model tests require two-step keyboard reclaim
for only the focused controlled session and a modal grant/deny prompt that
follows the inventory's pending mobile request; sink tests block every clone while
leaving other panes writable. Mobile wire operations exercise the same authority;
the Android app's input controls are covered by the isolated device fixture.

Protected-paste regressions hold the PTY writer, verify the handoff barrier is
already held, then drain a multi-chunk UTF-8 paste and require both bracket
markers before that barrier releases. Client tests require capability opt-in,
all-or-nothing oversize refusal and an 8 MiB queued-paste budget, plus at most one
4 MiB in-flight frame during reconnect.

## Mobile Input Transactions

Mobile claims require a delivered viewport, compatible desktop participants and permitted acquisition policy. Sequenced writes cannot repeat, cross a session move or survive disconnect; expiry must not corrupt a partial request.

`crates/scribe-server/src/ipc_server/tests/session_input.rs` drives production
session RPCs over bounded streams and captures actual PTY writes. A `List`
after the first typed character must drop the Pi wait without losing the
provider. Rejected input and wheel reports must leave attention intact.
The wheel case checks both SGR directions, stale mode and cell bounds, and
refusal without input permission. `apps/mobile/test/viewport_test.dart` checks
the touched cell after panning and keeps viewing gestures local. The harness also checks
initial-read and desktop opt-in refusals, text plus Enter, duplicate sequence
rejection, a paste written unchanged or bracketed by terminal mode and refused
when it carries an escape, scope changes and request-and-grant petitions. A petition appears in
the desktop inventory, a denial reaches the requester exactly once and reopens
claiming, and a grant creates a lease the phone adopts and types with. After release, old-generation
desktop keys and paste are refused while current-generation keys still reach the PTY.
A controller resize changes the Term and PTY winsize, a desktop resize during the
override is deferred, and release restores that deferred desktop size to both.
A warm-handoff payload serialized while a phone holds control carries no holder,
epoch or request, and sessions restored from it start with fresh authority. Closing the phone clears
its lease without closing either test session. A two-byte pipe forces a partial
request header across the real lease deadline; desktop control clears and the
remaining bytes still produce the expected Pong. A claim blocked on policy cannot
undo an intervening lifecycle revocation. A queued clipboard reply must send empty
contents if a mobile claim acquires authority before the PTY writer becomes free.

## Mobile Shared Input

A host set to share takes a phone's typing without a lease and takes nothing from the desktop. Leaseless input is sequenced, bounded to the setting and never survives the setting being turned off.

`crates/scribe-server/src/ipc_server/tests/session_input.rs` sets the sharing
mode on the fixture host. The status reports `shared` only after the first
delivered frame. While the desktop has not opted into session controls it
carries `DesktopUpdateRequired` instead and input is refused, so nothing is
typed past a desktop that cannot show it. After the opt-in the status offers
no claim and carries no epoch or refusal; a claim is refused; text with epoch
zero reaches the PTY once and a repeated sequence does not; the desktop's own
generation still passes the input gate; a resize is refused and the grid
stays the desktop's. Returning the setting to take control refuses the next
leaseless input before it reaches the PTY. The second test takes a lease,
turns sharing on and requires the stale lease refused, the status shared with
no holder, and leaseless input written. The third parks a claim on the policy
registry, switches to sharing and releases it: the claim is refused, no lease
exists and the phone shares.
`crates/scribe-common/src/config.rs` requires the two mode names to parse, the
retired `shared_single_typist` to load as take control and be saved back as
it, and an unknown name to be refused.
`crates/scribe-remote-core/src/client/tests.rs` requires the client to send
epoch zero on a shared status, send nothing for a claim the host never
offered, and reject a status that is both shared and leased.
`apps/mobile/test/screens_test.dart` opens a shared session and requires the
key row at once, no "Take control", the header's spoken "Typing is shared
with the computer", and a session menu without resize or release.
`python3 apps/mobile/run-device-test.py --share`, with `--soak` or
`--latency`, runs that flow against a sharing fixture, where the soak's
markers are typed with no claim and still counted byte for byte at the PTY.
The viewer test takes control, so the driver refuses `--share` alone.

## Mobile Self-update

The app's updater is tested against a local stand-in for the release page that answers the stable address with a redirect, as GitHub does. See [[client#Client#Mobile Session Client#Self-update]].

`apps/mobile/test/update_test.dart` requires a manifest to be read strictly;
a higher version code to be offered, downloaded and handed to the platform
byte for byte; the same or a lower code to be no update; a development build
never to ask; a failed check to be silent at launch and explained when the
user asked; and a download shorter or longer than the manifest said never to
reach the installer. With the clock moved, it requires returning to the app to
read the manifest again only once the last reading is a day old, a failed
check to be retried on the next return, and neither to clear a notice that is
showing. It also moves the stand-in's latest release on between
the manifest and the APK and requires the APK to come from the release the
manifest was read from, and requires Android's refusal to be shown while a
cancelled prompt is not. `screens_test.dart` stages the offer, its progress,
the closing notice and a failure on the first screen, and requires a
development build to offer no check at all.

The platform half has no automated test. It was run by hand on the API 36
emulator with two release-signed builds and the same stand-in. The first
update asked to allow installs from Scribe and then to confirm, and
confirming installed it. Declining that prompt instead left the offer in
place with no error, and the next attempt installed with no prompt at all,
within a second. Either way the app closed and reopened as the new version
with nothing on offer.

## Mobile Phone Interface

`apps/mobile/integration_test/device_test.dart` holds Android's and iPhone's answers to the phone interface to one behaviour: the same file runs on an Android emulator and on an iPhone simulator.

It requires state of exactly the limit to come back as written and a later
save to replace it, one byte more to be refused with the invalid-state code
leaving the earlier state intact, a version of the usual shape with a
positive build number, a name for the phone that is not blank, an answer
about the VPN, and a search that answers
within its window with at most the limit of well-formed addresses. Where the
machine running it advertises a service (`dns-sd -R` on a Mac), the search must
find it and resolve it to an IPv4 address and its port.
Each of its tests gives the phone two minutes, because tests on a device
have no limit of their own and a phone that never answered would otherwise
hang the run without naming what it was asked.

`apps/mobile/run-device-test.py`, which runs the viewer against the server
fixture on an Android emulator, takes `--simulator UDID` to do the same on a
booted iPhone simulator. Both are run by hand on a Mac: no workflow builds the
iPhone app ([[architecture#Architecture#Build Tooling#Mobile Release]]). A simulator shares its Mac's
loopback, so it needs no tunnel; the driver removes the app first, which is
what makes its next launch forget saved state. Because the simulator's app
is built only once the fixture's address is known, the driver has the
fixture wait longer for the phone through `SCRIBE_MOBILE_WAIT_MINUTES`.

Neither runs through `flutter test` on a simulator. That tool finds the
app's Dart VM by reading the simulator's log, and on GitHub's Macs it never
hears the app say where it is, so it waits until the job is cancelled.
`apps/mobile/ios/simulator-test.sh` builds and starts the app itself on a
port it chooses and has `flutter drive` attach and collect the results.

Every test on a device first waits for a simulator to finish starting the
app. Flutter turns accessibility on in every iPhone simulator a moment after
launch, and a test already running when it does is failed for a semantics
handle it never took, so which run failed was a matter of timing. The wait
ends when that setting arrives, or after five seconds on a real iPhone,
where it never does.

`apps/mobile/test/device_test.dart` covers what needs no phone: every refusal
code has its own wording, an iPad is not called a phone while a phone on its
side still is, a search asks for the service, window and limit
and does not believe a phone that answers with more, and the service name is
the one the server advertises and the one `Info.plist` allows an iPhone to
browse for. `apps/mobile/test/cells_test.dart` holds the numbers in a frame
to the Rust sources that write them. The app's Rust side tests itself:
every underline kind reaches the phone as its own number, inverse and hidden
cells are folded into the phone's own ANSI colours, held modifiers become the bits the key
encoder reads, a paste is plain text within the limit, a fingerprint reads as
the words its computer shows, a failed socket is worded without the system's
error number whether it failed a dial, a link or a handshake, and only a
lost link is worth trying again. One of each failure the shared client
reports must get its code, a sentence and its place among the codes that
mean a lost link. Every refusal must get a sentence of its own that carries
neither the reason's name nor a developer's wording, the same one a
session's control status shows; the walk over them is written so that a
refusal added to the shared client stops it compiling. A role newer than the
app views. A session the demo computer does not have, asked for through the
bridge the app calls, must be reported as ended with the link still
answering.

What the app shares with the desktop is pinned where it cannot be shared
outright. `scribe-remote-core` tests that agent states keep their fixed names
and that every byte of a Device ID has its own word. `update_test.dart` fills
in the manifest the release build script prints and requires the app to read
it, and requires the script's asset names and the desktop's download link to
be the ones the app asks for. A screen test requires the confirmation sheet
to show those six words with the full fingerprint.

## Mobile Demo Computer

The demo computer is tested through the app's real client, at three levels, because its whole point is that nothing in the app knows it is a demo. See [[client#Client#Mobile Session Client#Demo computer]].

The Rust tests beside it connect
[[crates/scribe-remote-core/src/client.rs#Observer]] to a fresh computer.
That client refuses an invalid layout or frame, so receiving them is the
check that the demo's are valid: four sessions with one waiting on a person,
a window of two workspaces whose first has a split tab and a single one, and
a preview of each. They then take control, type a command and read its
output, fit the session to 30 by 12 and scroll back, and require the size
to return on release. A phone that leaves must give back what it held and
find its typing still there on return, and input under an epoch it was not
granted must be refused. Each program is driven directly with a clock the
test supplies: the shell's directory walk, history, completion and control
keys; the agent's ask, work and idle; the server's log, its catch-up limit
after an hour unread, and stopping and starting. Everything the programs
print of their own accord must fit 46 columns. Wide characters and
combining marks at grids from one column up must lay out as valid frames.

`apps/mobile/test/demo_test.dart` runs the real `Connection` against the real
Rust side on a phone whose storage refuses and whose VPN is off, and requires
the demo to connect anyway, save nothing, search for nothing, and carry a
session through control, typing, resize and release. The screen tests require
the row on the first screen, with and without saved computers.
`apps/mobile/integration_test/demo_test.dart` is the same on a phone or
simulator through the interface itself, with no fixture and no computer: it
opens the demo, answers the agent and waits for it to finish, opens the
shell's runs and its board down to the issue a blocked one waits on, runs a
command in the shell, fits and releases it, and checks the demo was not
saved. Like the other device tests it is run by hand. Its taps wait a fixed
moment for a sheet or a screen to arrive and never for everything to come to
rest, because the bar's dot breathes for as long as the demo's run is going.

## Mobile Presence

The desktop always shows which phones are connected and what each may do. The list covers the machine, follows every arrival, attach, control change and departure, and is described per window.

The server test in `session_input.rs` reads desktop notices until the phone
is listed as viewing its session on opt-in, controlling after a claim,
viewing after release, sharing once the setting changes, without a session
after detach, and gone after disconnect.
`crates/scribe-client/src/share/tests.rs` requires the band text for one
viewing device, for control of one of this window's sessions with others
connected, and for several devices without control; a hover line per device
by role, a session of another window named as such, and the take-back hint
only when this window is controlled; the tab mark preferring the controlling
device; and the list forgotten on reconnect. The status bar test requires
the hover text on the device span, on the shared-window badge and on the
controller summary, and the warning colour only while controlled. The
titlebar test requires the tab's accessible name to say which device has it
open or controls it.

## LAN Approval Withdrawal

One answer to a LAN device approval must clear the prompt from every local window, without sending an older window a frame it cannot decode.

`an_ended_lan_approval_is_withdrawn_only_from_windows_that_can_decode_it` in
`crates/scribe-server/src/ipc_server/tests/session_observer.rs` pushes two
withdrawals at a registered local window: the one sent before the window
advertised `Hello.lan_approval_dismiss` never arrives, so the first frame it
reads is the one sent after.

## Remote Listener Retry

A remote transport that is wanted and down is retried by itself, without ever re-asking the keyring or disturbing a listener that is up.

The tests in `crates/scribe-server/src/ipc_server/remote_reconcile.rs` pin the schedule under a paused clock: only a wanted transport without a listener is retried, at 1, 2, 4 … 60 s; a missing identity waits for a reload while the other transport keeps retrying; a reload is served at once and starts the backoff over; and the LAN transport is looked at every 15 s without the Tailscale one being reconciled.

`crates/scribe-server/src/ipc_server/tests/remote_reconcile.rs` pins what a pass reports, given what tailscaled or the network read found and a runtime whose identity is already decided, so nothing asks the daemon, the interfaces or the keyring. A port still held by another listener fails every bind. Once released, the test repeats only `Retry(Bind)` passes for up to three seconds because a forked child may hold a duplicate until exec. The listener must converge; later passes keep the same accept task; a listener short of one address is rebound only after a reload; and a LAN pass whose binds all fail leaves nothing advertised.

`a_timed_pass_neither_asks_the_keyring_again_nor_forgets_a_failed_bind` runs the supervisor's own pass ([[crates/scribe-server/src/ipc_server/remote.rs#RemoteSupervision#pass]]), the whole body of its loop, three times on a timer and once as a reload: a refused identity stays refused and a short listener keeps its failed address until the reload. The schedule tests above drive a copy of the loop, so this is the one that fails if the reload-only step moves.

`a_config_reload_pokes_the_remote_supervisor_before_its_other_work` in `crates/scribe-server/src/ipc_server.rs` holds the live registry, which everything a reload does after applying the file waits on, and checks the supervisor is poked while the reload is still blocked.

A LAN listener coming up (which starts real mDNS) is not covered here.

## Env Store Session Lifecycle

A session's env-capture state leaves memory when the session ends, a kept envelope gets its last pending write, and a deleted one does not come back.

The `tests_lifecycle` module of `crates/scribe-server/src/env_store/mod.rs` drives the persist task against an in-memory envelope store whose writes wait for a permit, so a write can be held in flight under a paused clock. A retired session's armed change is written and then everything is forgotten; a session with nothing pending is forgotten without a write. A write held across `CloseSession` forget is withdrawn before the close delete finishes and leaves no status behind; the same write for a session that is still there stands and reports `Active`. A write that outlives a move is removed from the window the session left and the next persist lands at the new one; a write that outlives a move away and back, with no export in between, keeps the envelope and writes the current delta over it; a write that outlives an off-and-on leaves the replacement's envelope alone and the newest value saved; `forget_window` forgets only the sessions writing into that window.

`a_replacement_save_waits_for_the_old_key_delete` pauses the stale cleanup after unlink but before DEK removal, then schedules and retires a replacement at the same coordinates. Its final save starts only after cleanup completes and remains readable with its key.

`nothing_is_saved_until_a_disable_sweep_is_over` holds the disable transition while an armed persist fires and a replacement scheduler is requested. Neither writes until the transition ends, and then only the replacement does. `disabling_env_persistence_disarms_a_session_that_already_ended` in `crates/scribe-server/src/ipc_server.rs` runs the transition with an empty live registry and checks that the ended session's scheduler is gone.

`a_hook_queued_behind_disable_cannot_recreate_the_envelope` folds a change, holds scheduling behind a disable, and advances past the debounce. No write starts and no scheduler survives.

`a_disable_first_seen_after_a_fallback_start_deletes_what_was_saved` in `ipc_server/tests/config_applied.rs` starts on the fallback with an envelope saved. A client that connects while the file is missing leaves it, a file that turns the feature off deletes it, and one that turns it on keeps it.

`a_disable_deletes_every_envelope_there_is` disables with nothing left running, and moves an envelope to a new window and disables again while the sweep is at work. The store ends empty. `an_envelope_is_not_moved_during_a_disable_sweep` has a workspace move wait for the sweep.

`a_stalled_first_save_does_not_hold_up_a_stricter_policy_reload` in `ipc_server/tests/config_applied.rs` blocks the first in-memory save, disables persistence and re-enables it with a stricter clipboard policy. The policy reaches session defaults while scheduling waits. A final disable wins before storage is released.

`a_stalled_save_whose_shell_has_ended_is_wiped_by_the_disable` disables behind that stalled save and retires its session before releasing it; the sweep still deletes the envelope that lands. `repeated_disables_behind_a_stalled_save_queue_one_sweep` turns persistence off and on three more times behind it, checks that no second sweep is waiting, and that a save made after the final re-enable stands.

`the_sweep_retires_env_state_of_sessions_that_are_no_longer_live` in `crates/scribe-server/src/ipc_server.rs` removes one of two fixture sessions from the live registry, as the exit funnel does, and checks that the sweep forgets that one alone.

Not covered: the real state directory and keystore under these races, and the 30 s timer itself.

## Agent Activity After Reconnect

A window that asks for its session list is told which of its sessions an agent is acting on, not only on the next edge.

`a_session_list_is_followed_by_the_agent_activity_already_under_way` in `crates/scribe-server/src/ipc_server.rs` takes a lease on one of two sessions, reads its first edge, dispatches `ListSessions` as a reconnecting client does, and reads the list followed by the same active edge again and nothing for the idle session.

## A Peer Without Its Window

A remote desktop that no longer belongs to its window is not told about the window and cannot add to it.

`a_peer_that_lost_its_window_is_told_nothing_about_it` in `crates/scribe-server/src/ipc_server.rs` dispatches `ListSessions`, `Subscribe`, `RequestSnapshot`, `RequestBeadsBoard` and `CreateWorkspace` as a remote connection that holds the window id and is still attached to its sessions but is not in the share, and reads no frame back; the same five from the connection the share names produce the session list, the board and a new workspace. The guard table's pinned name lists in `message_policy.rs` carry the same five in the membership class.

`guests_of_a_share_its_owner_left_are_told_they_lost_the_window` detaches the owner of a free-for-all share and reads, on a guest's socket, `ShareEnded { OwnerClosed }` and then `WindowTakenOver`; the guest is no longer a member and its sink is gone from the window's session. `guests_of_a_share_switched_to_take_control_hear_why_before_they_are_displaced` pins the same order for the other way a share ends under its guests: the owner's switch back to take control sends `ShareEnded { ModeChangedToSingleController }` and then `WindowTakenOver`.

`a_remote_rejoining_a_window_the_owner_took_back_lands_as_lost_control` covers the one way a welcomed peer was not a member: under a sharing config the owner takes the window back, and the displaced remote's next claim, plain or takeover, is lost-control and adds nobody to the share.

## Mobile Connection Trust

The portable client must verify a saved host key before sending session data, on either route, and invalidate failed streams without retrying requests.

`crates/scribe-remote-core/src/client/tests.rs` uses a real local mutual-TLS peer.
Unknown and changed pins close before any LAN preamble; a matching pin proceeds
through approval and session welcome, announcing the name it was given with the
space around it trimmed. A blank name is announced as "Scribe mobile" and a
long one is cut to 64 characters. Dropping a reply invalidates the connection,
so subsequent requests cannot silently reappear on a new link. Each RPC owns its
stream while awaiting I/O; cancellation drops it and clears cached input control.
The phone's
platform adapter must additionally verify its VPN route before dialing a host
saved as reached over Tailscale, and `is_tailnet_address` is held to
Tailscale's ranges because it picks which of a name's addresses that dial
uses. `apps/mobile/test/storage_test.dart` holds that a computer trusted at
one address is known by its key at another and that any other key is not, and
[[crates/scribe-remote-core/src/client/tests.rs#a_refusal_reaches_the_phone_as_a_sentence]]
keeps the one-word reason a computer sends off the phone's screen.

## Mobile Session Observer

The authenticated observer must expose session viewports without changing window control, attachment sets or PTY size. Legacy window mutation messages and forged attachment identifiers cannot cross into the ordinary dispatcher.

`crates/scribe-server/src/ipc_server/tests/session_observer.rs` uses real live
sessions and the production session observer over framed streams. Catalog replies
omit launch secrets, a selected session returns a validated frame, stale IDs
receive typed refusals, and sending `CloseWindow` closes only the observer.
Desktop attachment sets, window shares and both sessions remain intact.
A second test connects the real portable client through the production LAN
handler over mutual TLS, reads a session, severs its transport and verifies the
connection slot is released without closing either PTY. The client must report
the reason it was severed for: a disable, a revoke, or a lost trusted network,
which is not a disable.
A third parks a pinned phone between its TLS handshake and its preamble,
withdraws the pin, and verifies the late preamble is refused `Declined` with
no slot or sever registration left behind.
Preamble fixtures decode the new offer through the legacy message type on both
the tailnet and LAN transports, verify its reserved desktop version cannot be
mistaken for a compatible client, and decode offer-less legacy frames of both
transports through the new type with exact-match negotiation preserved.
The general `scribe-test` daemon does not opt into desktop session controls; its
exhaustive dispatcher explicitly ignores that notice rather than claiming support.

The explicitly ignored `mobile_device_fixture` opens a loopback-only TLS peer over
two test PTYs for `apps/mobile/run-device-test.py`. Its test-only pin adapter accepts
fixture phone certificates without writing user trust stores. The driver runs
on an emulator, or on a USB phone given the explicit `--physical` flag and an
`adb reverse` tunnel to the loopback fixture. It clears only its own app, which is a package of its own: debug and profile builds install as `dev.scribe.scribe_mobile.test`, beside the app a person uses, so a run on a real phone cannot wipe that app's saved computers or the identity they approved. Until 2026-12-19 a test build installed over the app and the driver cleared it. It adds the fixture by address, verifies the real Flutter fingerprint sheet,
selects a session and reads the canonical viewport plus Android encrypted state.
Its control phase plays the on-screen keyboard through a stub: uncommitted IME text stays local, committed text
plus Enter go straight to the session, Ctrl+C comes from the sheet of extra keys, a latched Ctrl is applied to one typed character,
hardware character and arrow keys, and a confirmed two-line clipboard paste,
then releases control. It also reads the live-region and toggled semantics. A raw PTY fixture
checks exact input bytes in order without a shell or signal delivery. The host
tests `apps/mobile/test/keys_test.dart` and `notices_test.dart` cover the key
lowering and the bundled license entries. `terminal_input_test.dart` drives the
direct keyboard: committed text, one Backspace per removed character, Enter
from an action or a line break, composing text held back, a cursor move turned
into arrow keys and the padding restored after it is consumed. It also holds
the paste preview to its rule: only an iPhone sends one pasted line without
asking, and a line break of either kind is previewed everywhere.
`viewport_test.dart` checks that a drag walks a tall screen before asking for
history, that a sideways drag pans without asking for anything, that "Live"
returns, and that only a real pinch changes text size. `screens_test.dart`
stages every screen without a host: saved and newly found computers, first
run, sessions that need a person listed first with duplicate titles kept
distinct, the watching bar, fit-width, a dimmed disconnected frame, the key
row with its arm, lock and clear modifier cycle, a small phone at large
text, every screen at the largest text an iPhone offers (no overflow, with a
picture of each), and a one-row menu as wide as its sheet. With `SCRIBE_SHOTS=<dir>` it also writes a picture of each, which is how
the look is reviewed while the app blocks device screenshots.
It also covers the windows screen: a window's workspaces as
entries with only the first drawn, an entry's spoken label, a tab switched on
the phone leaving the host's own active tab alone, another workspace chosen
and the first one's chosen tab kept on return, the search field swapping
windows for a list, the list-only fallback for a host that cannot describe
its windows, and a nine-workspace window that shows nine entries and one
picture exactly as wide as the phone, with an over-full tab bar scrolling to
its last tab.
`painter_test.dart` renders one frame
through the viewport and through a per-cell reference with the real font and
requires identical text pixels, plus an edge-to-edge merged background run. The keyboard-height layout keeps the
original 80-column geometry. The fixture also commits a green classic Kitty
image and a blue Unicode-placeholder image; the driver requires both decoded
placements and samples painted pixels inside each. The explicit resize in the session menu
changes the host grid only while controlling, narrower on a phone and wider on
an iPad; release returns it to 80 columns.
Ordinary tests never start this listener, and no user shell or live server is used.

`connection_link_test.dart` runs the real `Connection` against a computer
that fails on demand. `Connection` is handed the function that makes each
attempt's dialer; `FakeHost` and `FakeRemote` in `test/support.dart` stand in
for the bridge's dial and session, while which failures mean a lost link stays
the Rust side's answer. On the test's own clock it requires a dropped link to
be redialled after 0.5, 1, 2, 4 and 8 seconds and then left to the user, with
or without a session open; a redial that connects to reopen that session and
start the count again; a session gone by then to be reported and not
reopened; a first dial that fails or a host that ends access to redial
nothing; a refused screen read to return to the list over the same link
without sending queued input; a refused control request to keep the session
open; control that ends to drop unsent strokes and latched modifiers; and input cut off mid-send
or left unconfirmed to leave a warning the reconnect keeps, never sent again.
Scrolling the screen left up while a redial waits must not call the redial
off; leaving the computer, the background and the user's own redial must.
A session that ends on the computer must return the app to the list on the
same link with nothing redialled and no control released, as must opening
one that has just ended; when the link itself proves gone it is replaced.
`demo_test.dart` asks the demo computer for a session it does not have, so
the code crosses the real bridge. An error that is no `Failure`, met while
reading a screen, the session list or a project, or while opening a
session, must end the link with a message, be reported, and redial nothing.
Leaving during an open or a send must block the next open until the old
attachment is released, then leave the link free to open another session.
Acknowledged input stays quiet. Unconfirmed input warns for every affected
session, including two with the same title. A loss reported by input starts
observation again after 500 ms without sending the input again. If a read
learns of revocation first, a later definitive refusal clears the pending
input's provisional warning. A late reply cannot change a newer session or
restore a checked warning. Composed text confirmed only after its link closed
keeps its warning, because the sheet still offers it; a typed key confirmed as
late does not.
Queued input and the Enter after a composed paste cannot cross into the next
session, and competing explicit sends behind queued strokes send once.
Leaving while a redial has its link but not its list must dial again and
watch that link's list. A session's end notice must not land on a newer link.
Access the computer ended, learned from a screen, list or project read or a
send, must survive the background and leaving the session with nothing dialled
until the user reconnects. A denied redial is the last; a busy computer is
dialled again on return to the app. A screen that is not ready must keep the
link with typing off, recover on a later read, and after five retries return to
the list on the same link. In Rust, a computer that ends the connection must be
told apart from a refusal, with its reason kept for later requests and read
even when the next request can no longer be written.
In [[apps/mobile/rust/src/api/simple.rs]],
`an_answer_that_beat_the_close_is_not_reported_as_closed` closes the session
from inside a request that then succeeds, and only the next one is refused.
A test there uses an in-memory peer to
check that a shutdown preserves its reason whether
it interrupts input or a read. A write that reaches the peer without a
receipt is uncertain; input waiting behind the interrupted read never goes
on the wire and is not uncertain.

The driver passes `--no-uninstall` to `flutter test` and `--keep-app-running`
to `flutter drive`, because both otherwise uninstall the app when they finish
and an uninstall takes its home-screen icon with it; it force-stops the app
itself instead.

`python3 apps/mobile/run-device-test.py --soak N` switches the same fixture to
a reconnect soak: the app opens N real TLS connections in sequence, takes
control, sends one marker command and releases each time. The fixture asserts
that exactly those markers reached the PTY in order with nothing duplicated or
lost, and the driver samples the app's PSS every two seconds and fails when the
last third of samples outgrows the warmed-up middle by more than 25% plus 16 MiB.
It also prints Android's per-category memory summary from its last sample.
`--profile` runs it through `flutter drive --profile` for memory figures. The
soak sends its marker through the Compose sheet, setting the field through its
controller, because Flutter accepts injected keyboard text only in debug
builds; the viewer test keeps the injected path. Going back from the session
must not open a further connection, which the fixture's exact count checks.
Because typing now raises the real keyboard on a phone, the soak's memory
figures include the 64 MB of window buffers Android adds the first time any
keyboard appears; `apps/mobile/MEASUREMENTS.md` records how that was isolated,
with every dated figure these runs produced. A
timed-out wait reports the text on screen, since the app blocks screenshots.

`--latency` sets `SCRIBE_MOBILE_ECHO`, which makes the fixture echo every input
byte and answer Ctrl+B with a second of scrolling coloured lines over one extra
connection. `apps/mobile/integration_test/latency_test.dart` then times sixty
hardware key strokes from press to painted echo, summarizes frame build and
raster times from the engine's own frame timings across the typing and the
scroll, and times a saved host back to a painted viewport. It asserts nothing
about the figures; they are evidence only from a profile build on a real device.
`--lan ADDRESS` binds the fixture to that address through `SCRIBE_MOBILE_BIND`
so the phone connects over Wi-Fi; an `adb reverse` tunnel adds tens of
milliseconds to back-to-back exchanges and is not valid latency evidence.
Without the flag the fixture stays loopback-only. `--tailscale ADDRESS` binds it to this machine's Tailscale address instead: the fixture then accepts as the Tailscale listener does, and the app adds it as a computer reached over Tailscale, so a phone with Tailscale up runs the same flows over the real tailnet, VPN check and address choice included. The fixture sets
`TCP_NODELAY` on accepted sockets as the production accept loop does.

## Mobile Project View

A phone must be shown the CI runs and the issue board of a workspace's project as the windows are shown them, sent again only when they changed. See [[client#Client#Mobile Session Client#Project bar and board]].

`a_phone_reads_the_ci_runs_and_board_of_a_workspaces_project` in
`crates/scribe-server/src/ipc_server/tests/session_observer.rs` puts one of
the fixture's two workspaces inside a project, publishes runs through the
path the tracker uses, and stands a board in as freshly read so that no `bd`
is needed. Over the production observer, with no session attached, it
requires the welcome to announce the requests; the heads newest first
without the one that was cleared; each workflow in the state a desktop's
band draws it; the lane totals to be the lanes' own counts and not the
number of issues carried; the totals and the lanes to name one revision; a
request naming what it holds to be sent nothing; and a run dismissed on the
computer to come back as a new revision, sent whole.
`a_workspace_outside_any_project_shows_neither_runs_nor_a_board` asks about
the other workspace and about a name that is no workspace, and requires the
empty project and revision zero for the board.
`a_summary_reads_what_is_held_and_starts_nothing` in
`crates/scribe-server/src/beads_board.rs` holds the cache to what a poll
every few seconds needs: nothing described before a read, a revision that
survives reading the same board again and moves when an issue does, no
refresh reserved by asking even once the copy has aged, a later failed read
keeping the board with its reason, and a board that is gone describing none.

`crates/scribe-remote-core/src/project.rs` requires a run state a build
predates to read as unknown and not as a failed reply, a reply with nothing
in it to be an empty project, a revision to name the content and nothing
else, and replies past their bounds to be refused. The client tests
`a_reply_may_leave_out_only_what_the_request_already_named` and
`a_project_past_its_bounds_or_left_out_unasked_is_refused` require content
to be left out only for a request that named it, or for a board that does
not exist, and a host that breaks that or exceeds a bound to be asked
nothing further.

The phone's Rust side tests the demo's project through the real client with
no session open, the script its run follows by a clock the test supplies,
that a run links to GitHub only for a repository GitHub could have named,
that the app is sent a project and a board only when they changed, and that
a run's times are moved onto the phone's clock.
`apps/mobile/test/project_test.dart` covers the choices the screens make:
a fresh active push leads before a stale one, queued runs never get a
completion time, stale running workflows freeze at their last check without
pulsing, and missing times are explained. It also checks elapsed time on a
phone whose clock is behind, how a board is summed up with the line to itself
and shared, where a board opens, and an issue's age from the times `bd` writes.
`screens_test.dart` stages a session in a project and requires the bar to
take no room until there is something to show and 44 dp after; each half's
spoken label; the runs sheet with both pushes, a copied link and a push
leaving while the sheet is open; the board opening on work under way, a
blocked issue's sheet naming the blocker that is on the board, the copied
id, the count a capped lane shows, and back returning to a session that was
never left. It also stages a board whose later read failed and one whose
computer went away, and takes the bar and the
board through the small-phone and largest-text checks. `demo_test.dart`
reads the demo's project through the real `Connection` and requires the
board's issues to arrive with the session, the project to be kept for
another session of the same workspace, and a session of another workspace
to show its own.

## Mobile Window Layout

The picker must see each window as its client laid it out, without ended sessions, and must be able to look at screens without attaching.

`the_observer_sees_each_windows_tabs_and_panes` and
`the_observer_previews_screens_without_attaching` in
`crates/scribe-server/src/ipc_server/tests/session_observer.rs` rearrange the
fixture's window into one workspace whose first tab's session has ended and
whose active tab stacks both live sessions. The layout drops the ended tab,
keeps the active tab active, and carries the split's axis, ratio and each
pane's grid. Previews answer a live session once however often it is named,
leave out unknown and ended ones, carry no images, and leave a later read
still needing its own attachment. `crates/scribe-remote-core/src/layout.rs`
tests placement by split ratio inside workspaces and tabs, the estimated
aspect, and rejection of a layout that is too deep or names a missing tab.

## Mobile Image Commit Boundary

A blocked terminal-image reply must not expose updated text with an older canonical image scene. View capture needs a consistent commit boundary independent of whether the PTY can currently accept a reply.

`crates/scribe-server/src/ipc_server/tests/session_graphics.rs` holds the actual
PTY reply writer while a Kitty transmit-and-display plus text crosses the real
reader. Once text processing advances, a snapshot under image/Term locks must
include both the text and the definition without waiting for reply delivery.
Quiet-session resize must clip canonical placements without waiting for another
PTY read. A timed-out synchronized update must erase images in the same locked
transition that flushes the buffered text erasure. A graphics query inside a
synchronized update must not make its internal parser checkpoint visible as a
mobile frame before the synchronization interval ends or times out. The same
blocked-capture case must terminate promptly when the session is cancelled.
A graphics-capable read receives the committed scene with its text; a text-only
read of an image-bearing view is refused. Pixel pulls are bounded to the scene
revision, definition size and chunk limit, and a freed image makes later pulls
report a stale scene rather than returning replaced bytes.

## Mobile Authoritative Frames

Production server Term and attach replay comparisons establish which state ANSI replay loses. Canonical mobile frames preserve visible cells and effective modes without serializing the host parser or mutating desktop viewport state.

`crates/scribe-server/tests/mobile_checkpoint.rs` drives continuous server parsing,
uses the production `take_session_replay` primitive at an attach boundary, and
compares the replayed client after identical subsequent bytes. It covers combining
marks, active SGR, inactive grids, partial sequences and Kitty keyboard modes.
Canonical MessagePack frames must preserve the source projection in every case.
History capture must leave the server display offset, cursor and dimensions intact.

## Portable Image Geometry

Desktop and mobile share terminal-image layer ordering, cell-space clipping, placeholder inheritance and aspect-fit calculations. Platform adapters must preserve those results when converting native rectangles or colors.

`crates/scribe-remote-core/src/image_geometry.rs` checks exact classic bounds and
cell clips, placeholder fit and partial-cell masking, z-order and Sixel chronology,
default placement selection, color-sensitive coordinate inheritance and invalid
coordinate/source handling. Frame-based placeholder projection must yield one
clipped cell per matching placeholder cell and skip foreign identities. The existing GPUI renderer pixel corpus remains the
running-window oracle after extraction.

## Mobile Portability Probe

The isolated mobile probe verifies incremental Unicode parsing and production image replay assembly, and reports state the current text replay cannot preserve. It is not an end-to-end remote or physical-device test.

[[tools/mobile-client-spike/core/src/lib.rs#fidelity_report]] compares continuous
output with a replay built from the current wire fields, then feeds the same
suffix into both models. Cases cover ANSI text, combining marks, active SGR,
inactive primary-screen content, a split escape sequence and Kitty keyboard mode.
The probe deliberately records representational gaps instead of claiming replay
parity. Its snapshot projection is a bounded diagnostic fixture, not the server's
snapshot implementation. The canonical image fixture runs through the production
CPU scene assembler without GPUI.

`tools/mobile-client-spike/app/integration_test/probe_test.dart` runs the real
Rust bridge on Android. It keeps composing text out of the terminal, commits
Unicode once, and reads back rendered pixels from the wide CJK glyph's spacer
cell. That pixel check catches a background pass that erases the preceding
glyph's right half even while the accessible transcript remains correct.
A constrained landscape/keyboard viewport must remain scrollable without a
layout overflow or a terminal column-count change. A bounded tap helper repeats
the reveal after late native keyboard metrics until the control is hit-testable.

`tools/mobile-client-spike/check-apks.py` checks both Android ABIs: the generated
APK must pass 16 KiB ZIP alignment, every packaged native library must have
16 KiB-compatible ELF load segments, and the bridge must be present without
PTY/process-spawn dynamic imports. This is not a 16 KiB device-runtime test.

Run `cargo test --manifest-path tools/mobile-client-spike/core/Cargo.toml` and
`cargo run --manifest-path tools/mobile-client-spike/core/Cargo.toml --example fidelity`.
iOS execution is deferred by the user; it remains unverified.

## Consolidated coverage

The suite keeps one strongest oracle per behavior and sends pixel assertions through the real GPUI client instead of a harness renderer.

The server binary imports the library instead of compiling server modules a second time. Library tests cover those modules and the handoff suite. The binary keeps its startup argument and log rotation checks.

### Screen and replay inspection

The harness exposes JSON snapshots for cell inspection and bounded replay comparisons for attach correctness.

[[crates/scribe-test/src/capture.rs#snapshot]] serializes authoritative pane state as JSON. The unused harness PNG renderer and its `screenshot` command were removed because no caller inspected those pixels; visual tests capture the shipped GPUI window instead.

The server now answers `RequestSnapshot` with a bounded `SessionReplay`. [[crates/scribe-test/src/daemon.rs#request_snapshot]] accepts that current response and the legacy `ScreenSnapshot`, while [[crates/scribe-test/src/daemon.rs#request_screen_pair]] freezes the settled replayed view before requesting the authoritative replay used by `replay assert-matches`.

Unused cursor and reference-file assertion commands were removed. [[crates/scribe-test/src/assert.rs#assert_cell]] remains the focused cell oracle, and replay equality owns whole-screen and scrollback comparison.

### Functional suite ownership

The functional aggregate discovers executable scripts directly and routes only cases needing special images, timeouts, or keyring setup through dedicated recipes.

Idle reconnect and daemon socket-loss smokes were removed because `attach-lossless.sh`, `cold-restart.sh`, and the real-client lifecycle suites cover stronger states. The functional workspace-split case was removed because it created ordinary sessions without exercising a split, and the session-isolation case no longer repeats reconnect or close coverage. Directly injected terminal-shortcut and keybinding scripts were removed because they bypassed client key translation; the visual keybinding matrix owns those effects.

Generated agent guidance stays covered by CLI units, while `tests/install/postinst-regressions.sh` owns packaged setup idempotence and foreign-file refusal. The live terminal-image continuity pass no longer invokes the complete viewer-sharing gate a second time.

### Visual oracle ownership

Overlay, dialog, and paste tests fail on observable output rather than leaving screenshots for manual inspection.

`tests/e2e/visual/overlays.sh` and `dialogs.sh` require bounded pixel changes for open, filter, focus, and dismissal transitions. The palette test wraps to the last command, enters a query with no results, then selects and replaces it to continue navigating. `paste-confirmation.sh` uses the shared pane to prove risky bytes stay off the PTY before and after Escape while plain text passes through.

`settings-entry.sh` and `settings-theme-picker.sh` check live behavior instead of collecting static page and hover screenshots. `settings-anchor.sh` measures the settings window's center on X11, both at first open and after moving its parent and raising settings again.

`settings-singleton.sh` drives the standalone `--settings` process from outside: a second launch exits and the first window moves over the launcher rectangle it sent, the server's quit frame ends the process and leaves its geometry on disk, the next launch opens at that size, and a close requested through the window manager (Alt+F4) saves the geometry as well.

The screenshot-only reconnect script was removed in favor of attach, server-lifecycle, and cold-restart assertions. Font zoom remains solely in `terminal-zoom.sh`, which checks both pixels and published cell geometry.

### Compact unit matrices

Table-driven cases retain branch coverage without one test function per input example.

Clipboard cleanup, LF-to-CRLF filtering, stop classification, child identity, animation policy, and macOS installer failure cleanup now group equivalent input/output cases. Shell-specific quoting still reaches the dispatcher through each quoter's direct test.

ED3 cases check filtered bytes and the read-and-clear flag together. Paste cases bound every frame and compare the joined bytes, including bracket markers. macOS hook repair cases supply a valid SessionEnd command when checking missing, stale, custom, and current status lines.

## Workspace Transfer Server Transaction

Focused server tests construct real live-session entries over PTY pairs and a
two-leaf authoritative window tree.

Success coverage asserts both trees, session ownership, env coordinates,
controller and viewer severance, source refresh, and destination activity-lease
rebroadcast. One fixture arms a held mobile lease, a pending paced resize and a
sink no participant owns on a session, then requires `TransferWorkspace`,
`TransferTab` and a cross-window `MoveWorkspace` each to leave no lease holder
and no pending resize. A non-controlling participant naming an existing window
as the target is refused `NoWindowControl` by both transfers.

Refusal tests serialize the workspace manager and env coordinates before and
after capability, handoff, ownership, sole-workspace, target-collision, and
env-staging failures; equality is the byte-identical-state oracle. The bounded
ledger is tested both before handoff and after a named-MessagePack handoff
round-trip. A concurrent handoff snapshot is parked behind the transfer gate,
then asserted to contain the whole post-transfer source and target windows;
the separately-taken pre snapshot contains the whole old tree.

Pure env-store tests cover successful sealed-byte staging and failed copy
cleanup with no partial target. Protocol tests round-trip
`EnvironmentRebindFailed` alongside every other refusal and retain the
old-peer default-false capability behavior.

`tests/e2e/func/workspace-transfer.sh` adds the disposable production-socket
oracle: it reports a rearranged tree, reconnects, leaves a transfer result
unread across a real server handoff, retries that transfer id against the
successor, and verifies exact source/target session trees plus the atomically
flipped agent-world `window_id`. It also proves old-client refusal and
old-server capability defaults without a network route.

## Workspace Move Server Transaction

Protocol tests and `scribe-test` IPC fixtures pin ids-only edge-insert and swap
requests, correlated results, every typed refusal (including `SoleWorkspace`),
and old-peer default-false capability decoding.

Workspace-manager tests derive exact populated-target edge trees, bidirectional
swap trees, ownership maps, and sole-source close/refusal outcomes. Server tests
activate unchanged live sessions over real PTY pairs in two populated windows.
They assert no replacement session is created, both env owners and workspace
identities survive, and outgoing sinks, and the attachments with them, are severed.

Share-route coverage runs a swap between two shared windows, each with a
remote participant. It asserts symmetry in both directions: every moved
session ends with no sink and no armed pending resize
(armed through the pacer before the move), while sessions that stayed keep
their window's sink; and neither window's participants retain a departed
session or adopt an arriving one. The frame oracle then reads each of the four
connections in order: exactly one `SessionList` with a tree, one `ShareRoster`
for that window, and a timed-out read proving nothing else follows. Separate tests assert stale source key/resize/search/
close frames for a moved session are refused (and a close through the
dispatcher leaves it alive) while the destination window is authorized, that a
remote participant holding control is refused `NoSourceWindowControl` with a
byte-identical state snapshot, and that the session-initiated route flips to
the destination window while an unmapped legacy session keeps its start-time
window. The disconnect race runs the source connection's disconnect cleanup,
which asks every live session for that connection's sink, after the destination
has attached the arrived session, asserting neither its sink nor its attachment
is clobbered.

Sole-source coverage removes the empty `WindowShare`, reads `Moved` plus
`WindowClosed`, retries the same move id, then named-MessagePack round-trips the
shared ledger through handoff and verifies the close bit survives. Refusal
coverage snapshots manager, live env, and share state around capability,
target-control, handoff, sole-swap, and injected env-staging failures while
asserting each typed outcome is still recorded. The existing concurrent
handoff/agent-world gate tests apply to moves because both transaction kinds use
the same `TransferGate`.

`tests/e2e/func/workspace-transfer.sh` is the network-none production-socket
complement: it creates two populated windows with stable launch identities,
checks legacy move refusal before mutation, edge insertion, bidirectional swap,
and a sole-source close, while retaining the phase-one unread transfer retry
after a real upgrade. It reads both `world` and origin-scoped `siblings` before and after the
edge move, and proves stale source input cannot reach the moved PTY while a
destination `AttachSessions` can. The harness reads each reported tree back
through `ListSessions` on the reporting connection before a second connection
depends on it: the server serves connections independently and answers a move
into a window with no stored tree with `TargetWindowUnavailable`.

## GitHub CI Tracking

Server unit fixtures verify the local push gate before any GitHub polling or client protocol is involved.

### Git ref-state detection

Tests exercise real loose, packed, and linked-worktree layouts plus native delivery and a synthetic reftable watch path.

Real Git fixtures canonicalize their temporary root before deriving expected worktree paths, matching Git's `/var` to `/private/var` resolution on macOS.

#### Disabled construction creates no watcher

Starting with the feature off returns no detector, receiver, worker thread, or filesystem watcher.

#### Non-repository CWD is ignored

An enabled detector given a normal directory returns without adding a watcher or treating repository absence as a server error.

#### Live enable seeds the latest directory

With the only blocking worker occupied, a pane reports a new repository while the watcher is starting. Once startup and queued registrations finish, that repository must already be watched.

#### Live disable stops ref watching

Disabling the server-owned control drops its worker and filesystem watchers, closes the internal event stream, and emits nothing for a later push.

A sweep paused in its session callback must release the disabled watcher. Its replacement prunes immediately, and the old sweep cannot prune the replacement's new watch when it resumes.

#### Receiver reacquires after re-enable

The tracker receives both live transitions and takes a fresh single-consumer event receiver after the watcher restarts.

#### Waiting on Git never holds the running check

With the repository map held by someone slow to let go, a queued registration, a queued sweep and a queued stop each leave `is_running` and the receiver hand-off answering at once.

#### Git runs outside the repository map

A push made after a repository is entered and before its baseline is in is reported once the baseline is installed.

The first test registers a repository in two steps, checks the map is free in between, pushes, sees nothing reported for four debounce periods, installs the baseline and receives the push as a same-OID generation. The second pins the registration number: a baseline taken for a registration that was released and made again is not installed into the new one, so the new registration still waits for its own.

`a_baseline_that_failed_is_taken_by_the_worker_for_everyone_registered` enters a repository, registers it a second time, fails the first registration's baseline, and checks the repository stays entered, the worker takes the baseline, and a push is then reported. `a_baseline_that_keeps_failing_is_retried_with_longer_waits_and_then_given_up` pins the waits (1, 5, 30 s) and, with no worker running, that the repository is released only after the last retry, and never over one failed rescan of a repository that has a baseline.

`the_sweep_resolves_paths_before_it_takes_the_repository_map` hands a symlink to the checkout to the whole sweep, which keeps the repository, and to the half that runs under the map, which does not follow it and releases the repository. `sweep_preserves_new_and_revisited_worktrees_after_the_session_snapshot` takes the session list, registers another repository and revisits an existing linked checkout, then returns the stale list. Both watches survive; the next sweep releases them if neither checkout appears in its list.

#### Git has a deadline

A command returns its status and both streams however much it prints, and one past its deadline is killed with everything it started.

The second test runs a shell that starts a 60 s `sleep` holding both pipes and waits on it, with a 500 ms deadline: the call returns without output inside ten seconds and the `sleep` is gone, which a kill of the shell alone would not achieve. Linux only, because it reads `/proc`.

`ending_a_command_that_cannot_be_killed_yet_does_not_wait_for_it` gives `end_overdue` a command that stays alive however it is asked and whose wait blocks until the test releases it: the call returns within its grace, and the wait is found on a reaper thread. `stopping_does_not_wait_for_a_worker_that_is_stuck` does the same for the worker join: a stuck thread is left running, a finished one is joined, a panicked one is reported.

#### Loose refs emit pushed head

A real push that advances a loose remote-tracking ref emits the canonical repository root, matching local branch-tip SHA, and configured remote's push URL.

#### Packed refs use logical state

A remote-tracking ref packed before the next push remains visible because the detector asks Git for refs instead of reading loose files.

#### Packed ref rewrites do not mimic pushes

Running `git pack-refs --all` without changing an OID produces no push event even though the watched storage files change.

#### Access events do not mimic generations

Non-mutating access to an exact ref path may request a logical rescan but cannot qualify that path as evidence of a same-OID generation.

#### Loose tags mark same-OID generations

A mutating event for an exact loose tag at a tracked branch-tip OID marks the emitted push gate as a new same-OID generation.

#### Annotated tags mark same-OID generations

An annotated tag's snapshot OID is peeled to its tagged commit, so it marks the same-OID generation gate exactly like a lightweight tag at the same head.

#### Linked worktrees resolve indirection

A real linked-worktree push resolves its private git dir and shared common dir through Git, then emits that worktree's canonical root and pushed branch-tip SHA.

Shared watches route by checkout, skip ambiguous tips and retain the surviving worktree after cleanup.

#### Reftable path fixture

Host Git 2.43 cannot create reftable repositories, so a synthetic resolved-path fixture verifies the documented `reftable` watch alongside `refs`, common dir, and private git dir paths.

#### Watcher debounces push events

A real native watcher receives one push's ref burst and emits exactly one internal event with its canonical repository root after the 250 ms debounce.

### Push-target repository resolution

HTTPS, SSH, and scp push URLs canonicalize to the receiving github.com owner/repo, while other hosts and extra path segments are rejected.

### Workflow rollup

Non-terminal workflows keep the rollup queued or running; all-terminal sets use failure, cancelled, then success precedence.

### Concurrent head windows

Multiple roots pushing one head share that head's window, while a second head opens its own window instead of replacing the first, clears nothing, and inherits no roots.

A fourth head retires the head opened first and publishes its `Cleared` delta to that head's roots only.

### Every triggering event at the head

One workflow file triggered twice at the same head by different events keeps both runs, so a `pull_request` run and a `push` run of the same file both reach the rollup.

### Active same-SHA generation

A trusted same-OID generation at an unchanged head reopens the active window in place, so an already-observed workflow survives alongside a second workflow the next response adds, with one rollup and no `Cleared` delta.

### Old-only generation response keeps polling

A settled head reopened by a trusted same-OID generation survives a response that still carries only the previous generation's terminal run, then adopts the new run once GitHub returns it.

A run returned unchanged while that generation is awaited keeps the observation timestamp the bar already shows, so the wait cannot advance a finished run's elapsed clock.

### Settled heads leave on the next sweep

A terminal head stays tracked while a generation could still follow it, and the first expiry sweep past its discovery window retires it. Sweeps driven by other repositories' polling leave live heads alone.

### Retag collapses to the newest run

Two runs for one workflow at the same head — an earlier failed attempt and a retag's newer run — collapse to the newest run id, so the superseded failure cannot poison the rollup.

### Server-wide request budget

One scheduler enforces the 5-second minimum cadence and 720-attempt rolling-hour ceiling across repositories.

### Zero-idle and auth-failure boundary

An idle tracker performs no auth or HTTP call, and failed token acquisition removes the relevant window before any HTTP request.

### Trusted API request

Production and loopback request URLs use the exact head-scoped run-list query without an event filter, while non-loopback API overrides fail before authentication.

### Observation timestamps and terminal stop

Provider timing survives subsequent polls and does not drive local view expiry. Nullable fields do not invalidate siblings.

Without provider timing a live run keeps its first observation. Revalidation clears stale state and a terminal rollup stops run polling.

### No-run discovery expiry

An empty discovery window expires at 120 seconds after exactly 24 permitted attempts and never publishes a bar.

### Rate-limit delay

On rate-limit responses `Retry-After` takes precedence. `X-RateLimit-Reset` delays the shared scheduler only with zero remaining quota. An ordinary error with 4,999 remaining does not block other repositories.

### Hot-upgrade active window

Handoff preserves dismissals even before the first observation, and keeps the generation baseline without the token. A retag recovers its baseline from a still-visible head after sweep. Expiring the retag wait keeps active runs polling.

### Detail scheduler follows subscribers

The server fetches jobs only for open panels, even after a shown run leaves the tracker. A second subscriber gets cached jobs. Final jobs stop scheduling and a replacement run at the same SHA invalidates cached rows.

### Detail interest authorization

A `ci_run_bar` participant may request jobs for a root visible in its window
whether it owns or only views the window. Incapable clients and foreign roots
are rejected, while close remains accepted after the root moves.

### Replay and workspace moves

A capable attachment gets `Welcome`, unexpired heads oldest first, then `SessionList`. Reconnecting restores the same three-head stack, including finished siblings, without duplicating snapshots or revealing hidden roots.

A CWD change clears the old root and replays the new one. Switching tabs in the same region also changes the project without a new CWD report. The server must send `WorkspaceNamed` for the selected tab before replaying its CI head and refuse CI details for the previous project when no other region shows it.

Disabling clears all retained heads and dismissals. In a single-controller move the source gets a clear, the target gets a replay, and each gets its updated `SessionList`. A subsequent job snapshot reaches only the target. A local participant joining an owner's window cannot dismiss the owner's head.

### Shown heads and their lifetime

What windows and phones are shown is one view the server owns, and a finished head leaves it by the clock. See [[server#Server#Sessions#GitHub Actions Tracking#Shown heads]].

`a_new_head_makes_way_for_itself_among_finished_ones_only` in
`crates/scribe-common/src/protocol/ci.rs` tests the one rule the server and
every window apply: a head already shown is replaced where it stands, a new
head drops finished ones but not a run still going, and the head cap holds.
`a_finished_head_is_shown_for_a_stated_time_and_a_running_one_until_it_ends`
requires ten minutes for passed and cancelled, a day for failed and for a
run the server lost track of. Expiry uses the server observation time, or the
last workflow update on older messages. Live heads and heads without either
timestamp have no deadline.
`a_finished_head_is_retired_from_every_view_when_its_time_is_up` in
`crates/scribe-server/src/ipc_server/tests/session_observer.rs` holds the
server to it with a clock the test supplies: a passed head stays until its
last second and then leaves the view and is `Cleared` to the window showing
it, a failed one stays the day, a running one is never retired, news of a
head whose time was already up shows nothing and takes an older copy of
that head off show, and a dismissed head stays hidden through its later
updates. `a_band_whose_time_is_up_goes_without_a_server_to_clear_it` in
`crates/scribe-client/src/ci_bar.rs` requires a window to retire its own
bands by the same lifetime, detail included, and never a run still going.

## Agent Control Surface

Checked-in suites cover the shared contract, server state machines and handlers, GPUI client surfaces, CLI discovery, installer-owned affordances, and the dedicated functional, visual, and performance harnesses.

### Common contract and configuration

Shared unit tests pin wire compatibility, DTO redaction, capability mapping, error envelopes, and safe config defaults.

`crates/scribe-common/src/agent.rs` serializes every request, payload, response, world DTO, screen DTO, action result, capability, policy mode, and typed error, then rejects forbidden keys including launch id, prompt state/text, conversation id, model, tool, and agent metadata. The exhaustive automation-action test asserts every current action uses the ordinary or destructive capability intended for it.

`crates/scribe-common/src/protocol/tests/agent.rs` round-trips the request, response, prompt, activity, correlated-action, and completion frames. In `protocol/tests/capabilities.rs`, legacy Hello/Welcome schemas omit `agent_api` and must decode to false; newer fields remain ignorable by old named-MessagePack schemas.

`crates/scribe-common/src/config.rs` proves an absent `[agent_api]` table leaves every axis at `Deny`, over-ceiling numerics clamp to their hard limits, and unknown keys are tolerated. Server config projection tests prove separate loads carry changed modes into the snapshot used by `ConfigReloaded`.

### Server policy and handler units

The server module tests each state machine independently and then exercises the shared dispatcher ordering.

Policy tests cover direct allow/default deny, headless prompt deny, correlated prompt parking, configurable timeout, exact-key burst reuse and boundary expiry, the 64-waiter cap, sticky decisions affecting one capability only, and live refresh cancelling pending work.

Activity tests use paused Tokio time to prove overlapping references cannot clear early, dwell is measured from final release, reacquisition cancels a stale clear, caller teardown releases only its leases, stale guard drops are harmless, and all-Deny refresh releases every lease.

Text tests cover soft-wrap joining, hard breaks, blank-tail trimming, wide-character spacers, image markers, UTF-8-safe byte truncation, exact-fit behavior, OSC 8 label retention without URI, real-grid wrapping, scrollback bounds, and alternate-screen history exclusion.

World tests assemble live-session, window-share, and workspace-manager fixtures, then assert one consistent snapshot, allowlisted AI fields, stable ordering, caller marking, same-window sibling filtering, and typed failure for absent or stale origins.

Dispatcher tests cover a real framed socket request under default Deny; policy-before-lookup for world, screen, actions, and input; screen identity and truncation; prompt allow/deny; capability reporting and live refresh; benign/destructive action separation; correlated completion/timeout/disconnect; input byte ordering and full-write acknowledgement; and the four-request admission ceiling.

### Audit contract

Server unit tests capture dispatcher audit events as structured fields.

`dispatcher_emits_one_complete_metadata_only_audit_for_every_outcome` exercises allowed screen content, direct denial, prompt denial, and busy admission. It requires one `agent_call` event per dispatch, the exact six-field schema, canonical target/name values, and `response_bytes` equal to the serialized `ServerMessage::AgentResponse`.

A sentinel embedded in terminal content must be absent from the complete structured capture. `request_metadata_uses_only_supported_target_kinds` constrains every request variant's target kind to `server`, `window`, or `session`.

### Client consent, indicator, action, and settings units

GPUI headless tests verify the client can render, answer, execute, and configure the negotiated surface without a display server.

Dialog tests require the capability, target, caller-supplied label warning, four decisions, Deny-on-Escape behavior, accessible title/body, and default Deny focus. IPC bridge tests pin prompt-id echo, correlated completion fields, create-session completion ownership, and failure when a completion-bearing create cannot enter the outbound queue.

Client action tests preserve completion across the new-window bootstrap and report the created session id. Activity tests fold duplicate edges idempotently. Titlebar tests require the leading glyph and AI dot to coexist, reserve both width budgets, and add the non-visual state to the accessible tab label.

Settings tests require all five `agent_api.*` controls on the appended Agent API page, read their modes from config, apply Deny/Prompt/Allow, and round-trip the result through the production TOML serializer.

### CLI and generated affordance checks

CLI unit tests walk the clap tree and require generated skill text to name every subcommand, report denied axes as unavailable with exact settings paths, and reflect Allow/Prompt changes.

The same suite parses every v1 command, enforces the 64-character caller label and full origin UUID, performs a framed one-shot exchange over an in-memory duplex stream, and validates versioned success and typed-error JSON envelopes.

`tests/e2e/func/pi-extension-harness.mjs` loads the packaged Pi extension, verifies six typed tool schemas, checks exact `scribe agent … --agent pi` argv, returns CLI JSON to the model, and proves an unset `SCRIBE_SESSION_ID` spawns nothing. `tests/install/postinst-regressions.sh` covers fresh Claude/Codex skill install, idempotent no-rewrite, regeneration after CLI output changes, and foreign-file refusal.

### Socket gating and client compatibility

Server IPC tests prove agent requests use the transient local pool, prompt and activity frames reach only participants advertising `agent_api`, and activity resolves through the session's owning window.

Prompt routing covers two capable windows with the origin window lexicographically later, plus denial when a known origin window cannot render the prompt; unknown sessions emit no frame.

The `scribe-test` daemon and IPC fixtures explicitly advertise `agent_api: false`; they tolerate the additive variants without claiming to implement an agent consumer. The dedicated recipes below instead drive the surface through the real `scribe` CLI inside live panes, so the harness itself never claims the capability.

### Background wait snapshot compatibility

One-shot World and Siblings replies remain decodable by older callers while current callers receive the background-wait state.

A server fixture retains a Pi session in `WaitingForBackground` and dispatches both snapshot requests without Hello. Missing and false `ai_background_wait` fields must produce framed replies that decode through the old five-state enum as `Processing`; true preserves `WaitingForBackground`. Context metadata and retained session state stay unchanged. CLI tests require both commands to advertise support.

### Functional agent E2E scripts

Container scripts exercise the real CLI-to-server control path from inside live sessions against a freshly configured server.

`tests/e2e/func/agent-read.sh` restarts the server per policy phase: an in-pane read under `deny` returns the typed `denied` envelope without disclosing a sibling's secret marker, then a read under `allow` returns the sibling's session id, title, CWD, and marker text. `tests/e2e/func/agent-world.sh` proves `world` marks exactly one caller row, `siblings` resolves the caller's window purely through the inherited origin, and `capabilities` reports surface version 1 plus the live policy modes.

`tests/e2e/func/agent-write.sh` holds the target PTY's raw-mode reader behind a file gate so a complete 64 KiB write cannot be acknowledged early, then proves the exact payload landed before the successful acknowledgement. CLI unit tests pin generated policy guidance, while `tests/install/postinst-regressions.sh` owns fresh install, idempotent no-rewrite, regeneration, and foreign-file refusal for the packaged Claude and Codex setup scripts.

`tests/e2e/func/agent-action.sh` runs in the visual image (`just e2e-visual-agent-action`) because correlated completion needs a real GPUI window: a `new-tab` action targeted at the named client window completes and returns a created session id that a following `world` call must contain.

### Visual consent and indicator recipes

Shared-pane visual runs prove the consent dialog and the tab activity glyph as rendered pixels.

`tests/e2e/visual/agent-consent-dialog.sh` parks a real in-pane read behind an `AgentPromptRequest`, requires the modal to change the window by at least 500 pixels, then sends Escape and requires the CLI to exit with the typed denial and no terminal content. `tests/e2e/visual/agent-indicator.sh` captures the tab strip before, during, and after an agent read, requiring the leading glyph to paint while the lease is held and to clear after the configured dwell.

### Performance budgets and response ceiling

`cargo bench -p scribe-server --bench agent_api` fails on budget or ceiling violations instead of only reporting numbers.

Each case runs 20 warmup plus 200 measured iterations. p95 budgets are 50 ms for serializing a representative 8-window/64-session world snapshot DTO, 100 ms for a viewport read, and 250 ms for a 1,000-line scrollback read, both dispatched through the production seam against a real populated `Term`.

Every serialized `ServerMessage::AgentResponse` must fit the 256 KiB `AGENT_MAX_RESPONSE_BYTES_CEILING`, including a deliberately over-ceiling screen fixture; the companion unit `serialized_screen_response_stays_within_the_hard_ceiling` proves the truncation lands on a UTF-8 boundary. A default-Deny read must complete without ever touching the session lookup, proven by a counting seam that stays at zero.

## Agent API action activity

Focused server tests cover action activity selection, lifetime, and refusal paths.

An authorized action emits activity for a valid same-window origin before correlated execution, keeps its lease until completion, and cannot clear an overlapping read/write lease. Activity clears only after the final release plus configured dwell.

Absent, stale, and cross-window origins emit no activity for window-targeted actions. `FocusSession` uses its explicit valid target instead of the origin. Direct and prompt denials never reach action dispatch or activity, and omitted targets with zero or multiple connected windows remain ambiguous without an activity transition.

## Architecture

CLI binary (`scribe-test`) dispatches subcommands to a long-lived daemon that holds an open IPC connection to scribe-server and buffers per-session state.

The two-process model keeps the server connection alive across many short-lived CLI invocations. The CLI process sends a single  over a Unix socket, the daemon executes it against live session state, and returns a . The CLI exits immediately after receiving the response.

### Error Model

Two exit codes distinguish failure kinds.  has two variants: `TestFailure` (exit 1) for assertion mismatches, and `InfraError` (exit 2) for socket, spawn, or timeout problems.

## In-Process Probes Under cargo test

`crates/scribe-test/tests/probes.rs` runs each of the eighteen in-process `scribe-test` probes as its own process, with the arguments its `tests/e2e` wrapper script uses, so `just test` and the Quality workflow cover them.

The probes drive production seams with no server, socket or display, but they are subcommands of a binary, so `cargo test` never reached them: only the Docker func image and the manually dispatched macOS workflow did, and neither `just e2e` nor any CI job names the wrapper scripts. Each test gives its probe a scratch directory under the system temp dir, a cleared environment, and `HOME`, every XDG directory and `TMPDIR` pointed into that scratch, then requires exit 0 and a non-empty evidence file. So the settings probe writes its `config.toml` there and never into the config of whoever runs the tests.

The probes stay separate processes because the decode scheduler and the image policy are process-wide `OnceLock`s, and a mutex runs them one at a time because several carry wall-clock budgets tuned for a probe running alone. All eighteen take six to eleven seconds in a debug build. The cost is one more build per platform: `cargo test` now also compiles and links the non-test `scribe-test` binary, about 25 seconds on four cores once its dependencies are built. The shell wrappers remain the entry points that publish evidence under `test-output/` for [[test#Test Harness#Terminal Image Release Gate]].

### Golden wire fixture matches the encoder

`golden_wire_fixture_matches_the_encoder` runs `terminal-image-ipc` against `tests/e2e/fixtures/terminal-images/ipc.json` on every platform, so a wire change that leaves the golden bytes behind fails `cargo test`.

`ipc_fixtures::verify` fails on a `remote_protocol_version` mismatch or on any byte of drift in the named MessagePack records. Nothing automatic ran it before, which is how the fixture stayed stale from 2026-10-30 to 2026-12-19 across at least three commits that changed the wire (two local-handshake fields and the remote protocol version). After an intended wire change, set the fixture's version if it moved, run the probe with `--dump`, and copy the `messagepack_hex` map it writes into the fixture.

### Every probe passes as its wrapper runs it

The other seventeen probes run on Linux, one `#[test]` each, and are `#[ignore]`d on other platforms until an automatic run has shown them green there.

They are accounting, client replay, client scene, convergence, framing, handoff, Kitty decode, mutations, observer parity, replay, replies and sharing, scheduler, server state, settings, Sixel decoder, state seam and transfer lifecycle. Nothing in them is Linux-specific and `tests/native-macos/terminal-images-metal.sh` runs the same set natively, but only from the manual workflow; `cargo test -p scribe-test -- --ignored` runs them anywhere. The settings test also repeats its wrapper's check that the run log carries no image payload bytes. `terminal-image-contract.sh` is a Python check rather than a probe and is not covered here.

## Terminal Image Client Scene

The functional harness applies owned fixtures directly to the production client CPU scene without touching a host Scribe process.

### Ordered live fixture stays atomic and bounded

The fixture proves operation order, commit-only publication, definition replacement, placement deletion, generation cleanup, scroll/erase/reset effects, typed quota rejection, placeholder copy filtering, and visible update-required mismatch copy.

## Staged Client Image Replay

The functional harness proves that a client staging the server's own planned burst never publishes a partial or superseded scene.

### Production Staging Probe

The probe drives real PTY bytes through the production server seam, plans each
burst with the server's replay planner, and applies every record through the
production client scene, so no case invents a record shape.

Atomicity is read off the published `Arc` identity: exactly one identity change
per burst, at the commit, and no image state visible on the pane before it.

Live records handed to the client between begin and commit are buffered, and
the scene they produce after the drain is compared against the scene the same
snapshot and the same records produce with no buffering at all. That equality
is what makes the buffer order-preserving rather than merely lossless.

A hard reset opens a genuinely newer generation, so the older snapshot and the
older live burst are both stale in the server's own terms. The snapshot is
refused with a typed error that leaves the published scene untouched, and the
buffered older burst is dropped at drain instead of resurrecting its
definitions and placements.

Six corruptions — a record and a commit without begin, a placement before its
definition, a dropped chunk, a truncated burst, and a record spliced in from
another generation — are each permutations of records the planner really
emitted. Each is typed, leaves the published scene in place, and clears its
staged state; one clean burst afterwards recovers the pane.

Cleanup is observable rather than asserted: a superseded scene's canonical
pixels are proven unreachable through a weak reference, an abandoned snapshot
leaves the pane charged only for the snapshot that follows it, and a live
stream past the buffer ceiling abandons the snapshot with a typed error.

### Docker Evidence Entry Point

`terminal-image-client-replay.sh` runs the production probe and propagates its
exit status. The probe owns every staging, ordering, staleness, corruption,
cleanup, and payload-free assertion and writes the reviewable JSON only after
they pass.

## Terminal Image Session State Seam

The functional harness exercises the production server-owned image seam without starting a host Scribe runtime or substituting a test-only engine.

### Production Seam Probe

The probe verifies split-read ordering through the server-owned seam.

It invokes the same shared reader-ingress function called by the live
`process_pty_chunk`. Controlled client and `Term` sinks derive exact call
counts, byte totals, and matching digests instead of relying on a declared
delivery label.

The probe completes a split Kitty command beside raw text and a Sixel mode
change, then checks shared immutable policy, ordering, screen ownership,
payload-free pending metadata, failures, candidate fallback, empty input, and
multiple boundaries.

An immutable zero sequence ceiling forces typed exhaustion through that same
production engine. Evidence confirms rejection leaves pending metadata,
canonical counts, active screen, sequence, and framer offset unchanged.

An 8 MiB Sixel transfer split across 64 KiB reads records exact framing work.
All 130 reads use direct parsing with zero speculative deep clones; the forced
near-exhaustion case separately records rollback parsing without claiming
byte-exact RSS.

### Docker Evidence Entry Point

`terminal-image-state-seam.sh` runs both typed probes and propagates their exit
statuses.

The probes own shared-ingress, routing, framing, exhaustion, fanout, and
MessagePack compatibility assertions.

## Terminal Image Observer Parity

The functional harness compares production image observations with the pinned real Alacritty `Term` without starting a host runtime.

### Production Alacritty Probe

The probe verifies one-processor terminal observation across image-relevant lifecycle transitions.

It drives the production `SessionTerminal` framer, real `Term`, existing ANSI
processor, delegating observer, image cursor-move helper, and resize observer.
Every span compares active cursor, saved cursor, deferred wrap, dimensions, and
modes directly with Alacritty state.

Cases cover last-column wrap and image cursor movement, per-grid save/restore,
DECSTBM margin scrolling, exact ED1/ED2 effects and cells, 1049 entry/exit,
same-span mode 7 and DECCOLM, split CSI/APC reads, and same-read text/image
chronology. Bottom-edge combining and width-two inputs compare emitted scrolls
with the real post-feed cursor and history. A 1,024-boundary read with adjacent
duplicate cuts proves source-order linear deduplication.

A forced typed image rejection runs through the same ingress seam called by
`process_pty_chunk`. Controlled production callbacks prove exact client bytes,
one real `Term`/observer feed, the retained typed error, and one payload-free
rejection diagnostic without replay or a second parser.

A real VTE synchronized update is buffered then timeout-flushed through the
observer with no fabricated input range. History/reflow resize cases prove both
grid dimensions, unavailable inactive cursor facts, and exact refresh after
screen activation. Evidence is schema-versioned and payload-free.

### Docker Evidence Entry Point

`terminal-image-observer-parity.sh` runs the exact production observer probe in
the functional Docker image and propagates its exit status. The probe owns the
Alacritty version, one-processor, payload-free, and lifecycle assertions.

## Transactional Image Mutations

The functional harness proves that canonical definitions and placements commit all-or-nothing through the production seam, with no host Scribe runtime and no second state engine.

### Production Mutation Probe

The probe drives real PTY bytes through framing, the pinned Alacritty `Term`,
and the transactional mutation commit in production order.

A transmit-and-display publishes one definition and one placement anchored at
the cursor its final chunk observed. An oversized source rectangle rejects the
whole compound command, so no definition survives a placement that could never
be published; placing an untransmitted image is a typed `image_not_found`
rejection rather than a panic.

An injected mutation-class storage rejection, calibrated against an identical
non-firing run, fails the following read. Canonical definitions, placements,
and session/process storage ownership all match the pre-read snapshot.

Delete cases separate identity from polarity. Lowercase `d=i` drops one image's
placements and keeps its data; uppercase `d=I` also frees the unreferenced
definition. An omitted `z=` operand matches nothing, while an explicit `z=0`
matches only the zero-index placement, so no omitted operand can become a
wildcard.

Filling the 128-image and 1,024-placement session ceilings evicts the oldest
entry first and publishes that removal before the mutation that displaced it.
Placements stay scoped to the screen that was active when they were created,
and entering the alternate screen creates a grid with no images on it.

ED2 clears every visible placement on its own screen while keeping canonical
image data; a hard reset drops definitions too. An ordinary line erase removes
only the Sixel placement sharing those cells and leaves Kitty graphics intact.
Erase rectangles and scroll margins are half-open, so a Sixel one column beyond
the erase and a placement anchored on the exclusive scroll bound are both
untouched. One resize clips the active and inactive grids alike.

### Docker Evidence Entry Point

`terminal-image-mutations.sh` runs the production mutation probe in the
functional Docker image and propagates its exit status. The probe owns the
engine, payload-free, ceiling, and transactional assertions.

## Client Convergence and Counter Safety

The functional harness proves that records published by the production server seam rebuild the same canonical scene inside the production client, and that an exhausted counter changes nothing.

### Production Convergence Probe

The probe adds the real client scene to the production read path, then compares
both canonical models.

Every read runs through framing, the pinned Alacritty `Term`, the transactional
commit, and publication, and the resulting burst is applied to
`LiveImageScene`.

Convergence is checked after every read over definitions, their replacement,
additional placements, soft and hard deletes, ED2, a hard reset, both screen
switches, a half-open scroll, and a resize that clips the active and inactive
grids alike. A hard reset opens the next generation on both sides, and the
client accepts the following publication under it.

Replaying an already-applied burst is refused with a typed staleness rejection
and leaves the published scene pointer-identical, so a duplicated or reordered
burst can never mutate client state.

Counter exhaustion is proven on the production path. A sequence ceiling reached
after framing rejects at the publication preflight, leaving canonical state
empty and nothing published. A generation ceiling reached by a hard reset
rejects before the reset can run, so the definition, its placement, the
generation, and the published scene all survive unchanged.

### Single-Read Image Burst

Eight images transmitted in one uninterrupted read all reach the client, each carrying its own pixels, proving a burst is not truncated to whatever the read decoded last.

This case supplies no caller payload at all, so it runs the seam the production
commit path runs: every definition has to be backed by the pixels the session
retained for it. The images differ in width and in colour, so a pairing that
drifted by one boundary either fails the exact canonical-length check and
withdraws the definition or delivers a visibly wrong picture — the case fails
either way.

### Docker Evidence Entry Point

`terminal-image-convergence.sh` runs the production convergence probe in the
functional Docker image and propagates its exit status. The probe owns the
publication, payload-free, convergence, and counter-safety assertions.

## Terminal Image Storage Accounting

The functional harness proves requested-storage ownership through the production session seam without exposing image payloads or claiming byte-exact RSS.

### Production Accounting Probe

The probe verifies reserve-before-allocation ownership and transactional replacement for every current retained image-storage class.

Real Kitty and Sixel final boundaries establish exact and max-minus-one session
limits through production ingestion. A valid split 2x1 Kitty RGBA transfer
retains 8 decoded bytes without an encoded duplicate. A 4x6 Sixel retains 4
body and 96 decoded bytes; geometric 48-to-192 canvas growth and 96-byte
compaction produce an exact 288-byte decoded-class overlap. Replacement of a
retained Kitty image requires a measured 1,060-byte simultaneous peak; a
1,059-byte ceiling preserves prior current, peak, owners, digests, and
state while attempt telemetry advances exactly.

Split Kitty commands preserve first-chunk controls and exercise real base64 and
RGBA allocations. More than 4,096 aggregate encoded bytes succeed across valid
chunks, one chunk above 4,096 fails, and chunk 32,769 fails before mutation.
Equal repeated controls are accepted, conflicts fail, and query boundaries
retain no canonical image state. Sixel completion drives the vendored decoder.
Two sessions sharing one policy admit a 1,064-byte process replacement peak,
while 1,063 rejects only later output publication and preserves both owners.
Observed-capacity cases prove exact 1,047 framer and 1,063 decoder observed
peaks and output-metadata reconcile rollback at each one-less ceiling.

The final boundary of a split transfer republishes the first command's controls
and control presence, so a last chunk carrying only `m=0` never publishes
default action, format, dimensions, identifiers, or quiet level.

A deterministic paused reservation holds one failing session transaction while
another session drops a detached 560-byte package: 32 command-body bytes plus
528 output-metadata bytes. With 592 provisional bytes, process current follows
`564 + 592 - 560 = 596`, then rollback leaves the foreign decoded owner at 4.
The committed 1,048 peak is restored instead of the in-flight 1,156 peak, and
the case requires the in-flight peak to exceed the committed one so peak
rollback cannot pass vacuously. The internal invariant stays specifically typed
without deadlock.

Production ingress cases reject candidate and confirmed-active framing storage
plus Kitty/Sixel canonical retention through exact typed storage errors. Each
case uses one real Alacritty `Term`, one ANSI processor, and the production
observer feed helper; exact client bytes and real terminal bytes occur once. A
two-Sixel read injects failure at the second canonical allocation and proves
one canonical replacement staged first. Allocation-class hit counts make this
case fail if rejection occurs during framing or decoding. Outputs, sequence,
definitions, placements, retained digests, and session/process current/peak
ownership all match the pre-read snapshot afterward.

Evidence distinguishes requested and observed current/peak counters, records
reservation attempts separately from later allocator attempts, and requires
all session/process current counters to return to zero after release. Immutable
fault injection covers requested, observed, reservation, allocator,
reconciliation, and poisoned-ledger failures. A deterministic capacity observer
proves extra charging and failed output-metadata reconcile rollback after allocation.
Mixed process/session snapshot cases cover both orderings for reserve and
reconcile: internal or counter failures outrank capacity limits, both ledgers
keep ownership state, and attempt telemetry reports the exact reached stage.
Real raw RGBA, zlib RGBA, PNG, and Sixel inputs each pass their measured exact
peak and fail at one less. Candidate, active, and EOF allocation faults compare
payload-free state snapshots and retry once without duplicate publication.
A zlib bomb under default policy proves work can be the first actual bound; the
same input with only its work ceiling raised isolates max-plus-one inflated-byte
QuotaExceeded. Both paths release every leased buffer.

### Consumed Metadata Ownership

Draining a committed metadata vector keeps its paired-ledger ownership charged until the backing allocation is actually freed.

Committed output metadata is consumed through its owning iterator. Class
counters stay charged while the iterator lives and while it is partially
drained, and return to their pre-commit currents only after the iterator drops.
Releasing ownership at the start of consumption would leave live bytes
uncharged and is rejected here.

### Grid Observation Accounting

Grid span observations and their effect vectors are reserved from the same session and process ledger pair before they are allocated.

One observed read produces spans whose effects are charged to the
grid-observation class while the commit is alive, and the class returns to zero
after that commit drops. A targeted refusal of the first grid-observation
reservation returns a typed rejection on the commit, keeps the terminal fed
exactly once, and leaves both ledgers at zero.

### Work Admission Ordering

Decoder work admission gates initialization instead of trailing it, so a refused decode never reserves the buffer whose initialization it refused.

A Sixel payload painting one 100x6 canvas costs 3,000 initialization work units
against a 1,000-unit per-command ceiling. The decode is refused with the frozen
quota category, the decoded-Sixel class shows no reservation at all, and every
ledger current returns to zero. Charging after the fill would leave the
canvas reservation in that class peak.

### Docker Evidence Entry Point

`terminal-image-accounting.sh` runs the production accounting probe in the
functional Docker image and propagates its exit status. The probe solely owns
payload-free exact-limit, replacement, rollback, cross-session, and zero-release
outcomes.

## Mandatory Decode Scheduling

The functional harness proves that every production decode takes a scheduler permit, that a foreign capability is refused before work, and that admission stays fair and bounded.

### Production Admission Probe

Real Kitty and Sixel bytes through the production seam each take exactly one
admission and give it back.

One Kitty RGBA transmit and one Sixel command produce one decoded image each and
exactly two admissions on the session's process scheduler. Released admissions
equal admitted ones, the queue and active sets are empty afterward, and both
session and process requested-storage currents return to zero once retained
storage is released.

### Capability Refusal

A permit is refused before any work whenever its issuer, session, generation,
target, or budget differs from the work presenting it.

One admitted permit is authorized against five mutated requests - another
session, another generation, another target, another storage budget, and another
byte count - and each returns its own typed refusal. A ticket issued by one
scheduler is refused by another, and a request larger than the byte ceiling never
enters the queue. Afterward the storage ledger shows no reservation, no allocator
attempt, and zero current bytes, so refusal itself charges nothing.

### FIFO Admission

Four tickets issued in order are admitted in that order even though their waiting
threads race for the single free slot.

A holder occupies the only concurrency slot while four tickets are issued and
four threads block on admission. Releasing the holder drains them strictly in
issue order; any barge would reorder the recorded admission list against the
recorded issue list.

### Cancellation and Deadline Retirement

Cancelling one target retires exactly that waiter, wakes its successor, and
reaches in-flight work without touching an unrelated target.

A cancelled waiter returns the cancellation refusal and leaves the queue, after
which the next waiter is admitted uncancelled. Cancelling an active permit's
target makes the permit report cancellation and makes the shared decode budget
refuse to open at all, while a same-target cancellation issued for a different
session reaches nothing. A waiter that outlives a 120 ms queue wait retires
itself once, and the queue is immediately usable again. Admitted and released
counts stay equal throughout.

### Bounded Queue Metadata

Queue metadata never exceeds the immutable depth ceiling, and an abandoned ticket
is pruned rather than parked.

With a two-slot queue, a third request is refused as full, peak queue depth stops
at two, and dropping both queued tickets without admitting them prunes the queue
back to empty with both abandonments counted. A second session decodes through
the production seam while an unrelated session holds one of two slots.

### Docker Evidence Entry Point

`terminal-image-scheduler.sh` runs the production scheduling probe and
propagates its exit status.

The probe solely owns payload-free admission, refusal, ordering, cancellation,
deadline, bounded-queue, and zero-ownership outcomes.

## Incomplete Transfer Retirement

The functional harness proves that every abandoned graphics transfer is discarded with a typed boundary, publishes nothing, and gives back its storage and decode admission exactly once.

### Stream Termination Paths

Nine hostile streams stop mid-transfer and are retired through EOF, reset, and
close.

Partial APC and DCS frames, a sequence cut between the two bytes of its ST
terminator, a payload split across two reads, an incomplete raw Kitty chunk, and
an incomplete zlib chunk each retire as one `truncated_sequence` failure carrying
the originating protocol. Reset and close discard framing silently because the
terminal context those bytes belonged to is gone, while stream end still flushes
an unclassified candidate as ordinary raw text. Every case ends with no
definition, no placement, no published image, an unchanged generation, no pending
transfer metadata, and zero session and process requested storage.

### Idempotent Repetition

Retiring an already-retired session changes nothing and cannot underflow the
storage ledger.

A session that retired a partial APC frame through both reset and close is
retired twice more. Each repetition returns an empty commit, the session and
process requested currents are identical before and after, and both remain zero
rather than wrapping below it.

### Refused Admission Paths

Cancellation and queue-wait expiry retire the transfer that requested the
admission rather than leaving buffered chunks behind.

With the single decode slot held by an unrelated session, a seam feeding a
non-final Kitty chunk blocks in admission. Cancelling exactly that session target
retires one entry and turns the read into a typed quota boundary with no pending
transfer, no retained bytes, and nothing published; cancelling the whole session

- what `retire_transfers` does on close - reaches the same queued admission. A
seam whose own admission outlives a 120 ms queue wait expires the same way, and
the scheduler counts the expiry.

### Reply Chronology

Query replies keep their issue order and stay ahead of the boundary that retires
a later incomplete transfer.

One read carries two Kitty queries followed by an unterminated transmit. Both
query boundaries appear in image-id order with strictly increasing output
sequences, and the stream-end retirement takes a sequence after both, so no
retirement can reorder a reply that was already owed.

### Docker Evidence Entry Point

`terminal-image-transfer-lifecycle.sh` runs the production retirement probe and
propagates its exit status.

The probe solely owns payload-free typed boundaries, invisibility, idempotence,
refused-admission, chronology, and zero-ownership outcomes.

## Authoritative Image State Assembly

The functional harness keeps one multi-session probe for behavior that exists
only when independently verified components compose.

### Cross-Invariant Assembly Probe

Two production sessions share one process policy.

In the first scenario, ordinary text precedes an incomplete Kitty chunk and a
later read moves the cursor before completing it. The assembled path must
publish exactly one image at that final observed cursor and immediately
converge with the production client scene.

The second scenario first gives session B its own committed scene, then fills
session A through deterministic eviction. Session A must evict only its oldest
image while session B's server and client digests remain unchanged. Both
sessions must keep distinct decode identities, their requested-storage currents
must sum to the one shared process current, and both client scenes must converge
at the end. Component-local accounting, scheduling, retirement, observer,
mutation, and counter assertions stay in their dedicated probes.

### Docker Evidence Entry Point

`terminal-image-server-state.sh` runs the assembly probe and propagates its exit
status.

The probe writes a payload-free manifest containing only split publication,
cross-session eviction isolation, and final convergence evidence. It neither
requires child artifacts nor remaps specification criteria.

## Image Replies and Viewer Sharing

The functional harness certifies the server's reply write-back, capability latch, and capable-sink fan-out against the production sink set, without starting a host Scribe runtime.

### Reply and Capability Probe

The recorded reply order is the production order, so the corpus outcome `kitty_ok_precedes_da1` is observed rather than declared.

The probe drives the pinned `kitty-query-order` fixture through production
framing and the real Alacritty terminal, then asks the production reply planner
and the terminal's own event queue what each owes the PTY — image replies first,
terminal replies second. Replanning the same committed read proves a reattach or
replay adds no second reply, and planning it against a disabled session proves
the discovery reply disappears entirely.

The quiet case drives one rejected command — an unsupported transport — through
the same production framing and reply planner once per quiet level, so only the
`q=` operand differs between runs. It requires `q=0` and `q=1` to answer
`ENOSYS` and `q=2` to answer nothing, which pins `q=1` as a success-only
suppressor rather than a blanket one. A fourth run spells an undefined `q=9`,
whose level is unreadable, and requires the failure to stay loud rather than be
swallowed.

The kill-switch case latches a session, disables it, writes the same value
again, and re-enables it, recording each transition. It checks that DA1 gains
attribute `4` only while the capability is live and never twice, that a disabled
session owes no Kitty reply and admits an ordinary text viewer, and that a
capable viewer must re-latch after re-enable.

The capability case runs its admissions twice — once with viewers present and
once after — because the latch is session state: the same capable viewers are
admitted and the same incapable viewer is refused with the same typed required
and offered subsets either way.

### Viewer Fanout Receipts

The fan-out cases install real bounded output queues on the real per-session
sink set and read each connection's delivered frames back off its own pipe, so
"this viewer received the burst exactly once" is a receipt rather than an
inference.

One committed fixture burst is fanned out with zero viewers, one capable viewer,
two capable viewers beside one incapable connection, after a non-additive
controller re-point, and after a detach. The incapable connection must receive
nothing while the capable ones each receive the whole burst once; the displaced
viewers must go silent without any latch change; and a viewerless session must
deliver nothing while still holding its capability.

### Docker Evidence Entry Point

`terminal-image-replies-sharing.sh` runs the production probe and propagates its
exit status.

The probe owns reply ordering, quiet levels, DA1, kill-switch, fanout, refusal,
and payload-free assertions and writes reviewable evidence only after they
pass.

## GitHub CI Opt-in

Unit checks pin the default-off network boundary and its existing settings and live-reload paths.

### Config parsing

A missing `[github_ci]` table leaves tracking disabled, while an explicit `github_ci.enabled = true` parses as enabled.

### Settings round trip

The Terminal page exposes a labelled toggle whose reader and apply path round-trip `github_ci.enabled` without a separate UI persistence route.

### Live projection

The server's process-wide eligibility value follows false, true, and false writes so `ConfigReloaded` can apply the setting without a restart or idle probe.

## GitHub Actions API Fixture

The Docker E2E images share one deterministic GitHub Actions REST fixture for offline CI-tracker tests.

### Loopback scripted API

The fixture binds only `127.0.0.1`, filters workflow runs by `head_sha`, serves per-run jobs, advances finite JSON scenarios, honors ETags, and appends every request to JSONL.

One script proves the same binary and API-base env seam in both `--network none` images.

## GitHub CI Functional E2E

Docker coverage drives the real push watcher, tracker, capable IPC, and client state model against the loopback Actions fixture.

The container cannot prove installed `gh` auth or current github.com behavior.
The [maintainer manual verification](../specs/023-gh-ci-run-bar.md#maintainer-manual-verification)
owns those release checks against a real repository.

[[crates/scribe-test/src/daemon.rs#handle_ci_run_state]] exposes the owner's state, while [[crates/scribe-test/src/daemon.rs#observe_shared_ci_messages]] requires a real two-participant share before projecting fanout. Both reuse [[crates/scribe-client/src/ci_bar.rs#CiRunBars#apply]] and [[crates/scribe-client/src/ci_bar.rs#CiBarModel#build]].

### Push-gated client state progression

A local bare-repository push produces the first visible state within 10 seconds, progresses to success, and leaves the last running state stale when the API disappears.

The queued reply has a null name and branch. The final run lasts 135 seconds on GitHub's clock despite the faster fixture and remains visible on the server's observation clock.

After a failed run 104, a loose tag delete and recreate at the same tracked OID opens a new generation. An old-only response stays in discovery, then run 105 alone owns the running and successful rollups and browser URL.

Unrelated local refs, access events, and `pack-refs` storage rewrites make no request. The same run retains the disabled and enabled-idle zero-request checks and the shared scheduler cadence.

The same run proves zero requests after a disabled push and across one enabled idle scheduler interval. Before the enabled push, a second capable local connection sets explicit join intent. Both sockets are local, so the observer checks its assigned participant ID and a distinct local peer in the daemon window's two-person roster.

The functional aggregate passes the loopback fixture URL to `ci-run-details.sh` before starting the container, so the server and test agree on the API endpoint.

That participant stays connected through the final production `CiRunState` fanout. Its client model receives exactly the owner's head and state, exposes no host action, and leaves the daemon owner with its trusted run URL.

## Image Settings and Diagnostics

The functional harness certifies the terminal-image master switch, the resources a disable frees, the diagnostic catalog, and the renderer-failure taxonomy without starting a host Scribe runtime.

### Master Switch Round Trip

The switch is proven default-on and proven to survive a disable and a re-enable through the shipped settings surface rather than through a hand-written config.

The case finds `terminal.images.enabled` in the production Terminal page control
list, requires it to be a labelled toggle, and reads its value back through the
settings window's own reader. A config that never mentioned images must still
parse as enabled. The disable and the re-enable go through the shipped
`apply_settings_change` path against an isolated config root, and each write is
read back off disk as a plain boolean inside `[terminal.images]` — scoped to
that table, because several unrelated tables also carry an `enabled` key.

### Resource Release and Text Fallback

Disabling a latched session frees everything it holds while the terminal's own text stands, which is the property that makes the switch a safe rollback.

The case commits the pinned RGB fixture wrapped in ordinary text, records the
committed definitions, placements, and charged session storage, then releases
through the production seam. Afterwards the definitions, placements, pending
transfer, and both storage counters must all be zero, a second release must free
nothing, and the visible grid text must be byte-identical and still contain the
application's surrounding words.

### Truthful Advertising While Disabled

A disabled Scribe must not answer a discovery probe or claim a capability, because a false claim makes an application emit graphics nothing will draw.

The case plans the pinned query fixture's replies with the switch on and off,
requires the answer to disappear when off, and checks that DA1 gains attribute
`4` only while enabled. It also requires the connection subset to be empty, a
latch attempt to fail while disabled, and a capable viewer to latch again after
re-enable.

### Renderer Failure Taxonomy

A failed window operation and a bounded per-image rejection are different things, and only the first means the renderer is unusable.

The case classifies a failed paint, a failed atlas drop, and a view-limit
rejection through the production predicate, then checks each one's payload-free
diagnostic category. It publishes the pinned client-scene corpus into a live
scene, applies a renderer-unavailable rejection, and requires the localized
notice to appear while the scene's definitions and placements stay exactly as
they were.

### Payload-Free Localized Catalog

Every frozen rejection category has one distinct human-readable message that cannot interpolate anything, which is what makes payload-free diagnostics structural.

The case walks the complete taxonomy, requires the messages to be distinct and
free of placeholders, digits, and control bytes, and serializes a fully
populated diagnostic record to confirm it carries only enums and numbers.

### Docker Evidence Entry Point

`terminal-image-settings.sh` runs the production probe with an isolated config
root and propagates its exit status.

The probe owns settings, release, advertising, renderer, localization,
saved-config, and typed evidence assertions. The wrapper keeps the distinct
process-output trust check by refusing a run log containing the fixture payload
or a graphics control string.

## Combined Image Replay

The functional harness certifies generation-tagged replay, bounded chunking, and backpressure recovery against the production planner and the production sink set, without starting a host Scribe runtime.

### Maximum Scene Stays Bounded

The largest scene v1 admits is planned in full and every record is measured, so
"bounded" is an observation rather than a claim.

The case builds the frozen retention ceiling out of maximum-dimension images,
plans the burst, and records the chunk count, the largest chunk, and the largest
encoded `ServerMessage`. It fails if any chunk exceeds the replay chunk ceiling,
if any record fails its own decode validation, if a frame approaches the IPC
message ceiling, or if the chunk count is not exactly the bytes divided by the
ceiling.

### Atomic Late Attach

A viewer that joins a session which already has a scene must receive the whole
scene before any delta, and never a fragment of one.

The case installs a sink through the production buffering attach, fans the
committed live burst at it while it still owes a replay, then delivers the
planned replay and releases the attach. It reads the viewer's own pipe back and
requires that no live delta was delivered to a scene-less sink, that every
replay record carried one generation, that `Commit` was the last record, and
that the observed wire order is begin, definition, chunk, placement, commit.

### Idle Attach Drains Replay Debt

A viewer joining a session whose application has gone quiet is caught up by the
attach itself, so an idle pane is never a reason to paint text without images.

The case commits the pinned fixture, attaches a capable viewer through the
production sink path, and then drives only the attach path's own drain — no PTY
read follows. It requires the fresh sink to owe a replay, that drain to clear
the debt, and the viewer to read a complete burst off its pipe. It then attaches
a second viewer with the master switch off and requires that one to receive
nothing and keep its debt, because a retired scene must not reach a late viewer.

### Dropped Output Recovery

A saturated viewer sheds this session's queued output, stops receiving deltas
entirely, and is caught back up by one fresh combined replay.

The case floods a live sink with maximum-size definition chunks past the
connection's shed ceiling without ever reading its pipe, then checks that the
sink is in replay debt, that a following live burst reaches it zero times, that
one recovery burst clears the debt exactly once, and that the viewer reads a
complete replay commit off its pipe afterwards.

### Viewerless Output and Simultaneous Viewers

A session with nobody watching keeps its canonical scene and owes nothing, and
several viewers that join later are served by one plan.

The case fans a burst with zero sinks attached, then attaches two capable
viewers and requires both to owe a replay. One planned burst serves both, each
receives every record exactly once, and the planner's counters are identical
whether one viewer or two are being served — which is what "no per-sink retained
duplicate scene" means in evidence.

### Docker Evidence Entry Point

`terminal-image-replay.sh` runs the production probe and propagates its exit
status.

The probe owns maximum-scene bounds, wire ordering, replay debt, overflow
recovery, viewer-count independence, and payload-free assertions.

## Terminal Image Handoff

The functional harness certifies that a session's images survive a server upgrade, by pausing a real session mid-stream and measuring the successor against the same fixture fed to a session that never paused.

### Ordered Resume Without Loss

A paused-and-resumed session has to be indistinguishable from one that never
paused, which is the only definition of "no loss" that cannot be argued with.

Three fixtures pause at three different kinds of boundary: inside a Kitty APC
string, inside a Sixel DCS string, and on a complete command boundary partway
through a chunked Kitty transfer. Each pause exports through the production
handoff seam, round-trips the payload through `MessagePack` as the upgrade
socket does, installs it on a fresh session, and then feeds the exact bytes the
sender never read.

The case fails unless the successor resumed from the sender's byte offset, ended
on the control's offset, matched the control's generation and output cursor,
holds canonical definitions and placements equal to the control's, and published
records identical to the control's. It also fails if the APC pause did not hold
a Kitty string, the DCS pause did not hold a Sixel one, or the chunked pause
carried no in-flight transfer.

### Maximum Scene and Payload Ceiling

The largest scene v1 admits has to cross the upgrade in wire-sized chunks, and a
scene that does not fit the payload must be dropped whole rather than truncated.

The case plans the frozen retention ceiling as maximum-dimension images and
fails if any chunk exceeds the replay chunk ceiling, if any record fails its own
receiver-side validation, if the scene does not fit the handoff image ceiling,
or if the chunk count is not exactly the bytes divided by the ceiling.

A real committed scene is then exported against a ceiling too small for it. The
session must still travel with its generation, cursor, and framing while its
burst collapses to `Begin` and `Commit` — two records, no definitions. Two
malformed bursts are also offered to a receiver: one whose chunks were removed
so its `Begin` counts over-promise, and one that places an image it never
carried. Both must be refused outright.

### Version Compatibility and Downgrade

Old-to-new restore, new-to-old refusal, and the config downgrade that makes
rollback something other than a cold restart are one connected mechanism, so
they are measured together.

The case requires an image-carrying pre-Pi payload to declare v7 and an
image-free one to declare v6, and requires the image-free payload's bytes to
omit the image key entirely rather than carry it as nil. It decodes the
image-free payload into the current struct and requires an absent scene,
decodes the image-carrying payload and requires its scene intact, requires a v6
receiver to refuse v7 and accept v6, and requires an image-era v7 receiver to
accept both. Finally it exports the same committed session with images disabled
and requires that nothing at all was exported. Pi's v8 precedence is covered by
[[test#Test Harness#Pi Provider Compatibility#Remote and handoff version gates]].

### Docker Evidence Entry Point

`terminal-image-handoff.sh` runs the production probe and propagates its exit
status.

The probe owns partial-string resume, in-flight transfer, control parity, scene
bounds, malformed refusal, version, downgrade, and payload-free assertions.

## Layered GPUI Terminal Images

The visual harness exercises the production terminal image renderer and its view-local GPUI cache inside Docker.

### Renderer phases and lifecycle stay pixel-stable

The 2x corpus samples phases, geometry, placeholders, Sixel chronology, scroll/resize, deletion, pressure, eviction, pane close, and recovery.

It also verifies max/minimum uploads, max-plus-one refusal, and the native
unattended lifecycle.

## Pinned Terminal Image Application Corpus

`terminal-image-apps.sh` runs the released Yazi, Chafa, and gnuplot builds the contract pins inside a real GPUI pane, over direct PTY and over in-container SSH.

### Pinned applications reach a working image path

The rig replaces the entrypoint's client with a freshly launched one against a
clean log, because only a capable viewer latches a session and an unlatched
session answers no discovery probe at all.

When that process restores several windows, the corpus maps its first attached
session to the X11 window logged by the same backend and drives that exact
capable pane.

No image-specific environment is set: terminal images are on by default, so a
plain `scribe-client` is already capable.

Each step is typed into the pane with `xdotool`, runs from a generated script,
and signals completion with a sentinel file; the server's per-session evidence
line supplies the counters the step asserts on.

Asserted per step: the owned Unicode-placeholder fixture leaves a live
placeholder placement, Chafa's `--format kitty` leaves a classic placement and
Chafa's `--format sixels` a Sixel one, gnuplot's `sixelgd` decodes a Sixel
image, and Yazi's generic Kitty query is answered before it draws through
Sixel. No step may raise a typed graphics failure. Every application repeats
over SSH with no terminal spoofing anywhere, and the versions are checked
before the first assertion so a moved package cannot masquerade as the pinned
one. Evidence lands in `test-output/terminal-images/linux/apps/`.

## Running Client Terminal Images

`terminal-images-visual.sh` is the only image corpus that asserts pixels in the shipped GPUI window for bytes a shell wrote on a real PTY, so it fails whenever any link between the server's PTY reader and the painted frame is missing.

The renderer corpus paints a synthetic scene, the functional corpus drives the
server with no window at all, and the application corpus proves the pinned
programs reach the server's counters. None of them can observe the live
publication seam, which is what this corpus exists for.

### A running client paints every image path

Each phase feeds one generated payload to an image-capable client's pane and counts, across the client window, the pixels matching that phase's saturated colour.

Every solid source is a 32x32 (or 24x24) block carrying Kitty `c=`/`r=`, so the
painted box is a known number of *cells* whatever the container's font metrics
are, while each transfer's base64 stays inside the frozen single-chunk ceiling.
A one-pixel source would upscale through its own edge falloff and never reach a
solid colour. The pane runs one file-driven loop rather than taking a typed
command per phase, because a rejected transfer makes the server write a
protocol error back to the PTY and readline would take those bytes as the next
command. Counts come from two ImageMagick `-opaque` passes; every colour used
is absent from Scribe's own chrome, so an image-free frame measures zero.

Asserted in order: an `f=24` RGB, an `f=32` RGBA whose transparent half stays
unpainted, an `f=100` PNG, and a Sixel raster each paint their box; the pinned
Unicode-placeholder fixture paints its aspect-fitted cells; `z=-1` leaves text
above the box while `z=1` covers it; a `y=18,h=12` source rectangle paints only
the kept rows; scrolling clips the box against the top margin; a window resize
and a vertical split both keep it; `a=d,d=I` and RIS both take it off the
screen; a relaunched client replays it out of canonical state; pinned Chafa
paints through both Kitty and Sixel; an over-limit transmit paints nothing and
leaves the pane usable; and after `terminal.images.enabled = false` a client
attaching next paints nothing while the pane keeps running commands.

The over-limit phase asserts the refusal itself, not just absent pixels, and the
server records that refusal with `debug!`: an over-limit transmit is an ordinary
typed failure boundary rather than a PTY-chunk error, and refusals stay at debug
in production because they are attacker-triggerable and must not be sprayable
into the log. The suite therefore runs under `just e2e-visual-terminal-images`,
which raises the server's level, and fails fast naming that recipe when the
configured level cannot carry the evidence — a filtered-out line is otherwise
indistinguishable from a server that never rejected anything.

Two mechanics keep the relaunching phases honest. The container leaves more
than one window with nobody viewing it, and one client process reopens all of
them. The corpus maps each restored session to the X11 window logged by its
backend and focuses the image session directly, rather than depending on which
window the server assigns first. Each relaunch then issues a cursor save/restore,
since the server drains a new sink's replay debt on the session's next PTY read —
six bytes that carry no image information, so what they reveal came from
canonical state. Evidence lands in
`test-output/terminal-images/linux/client/`.

## Terminal Image Safety and Continuity

`terminal-images-functional.sh` is the only image corpus with a live scribe-server, a real PTY, a real detach, a real hot-reload, and a real SSH hop in the loop, so it asserts what a session keeps across those events.

Every other terminal-image functional script drives production code in-process.
This one deliberately does not re-derive their unit behavior; it runs the owned
fixtures through a session an application could have been sitting in, and reads
its conclusions off the server's own per-session evidence line.

### Live Capable Viewer

Only a capable viewer latches a session, and only a latched session parses graphics at all, so the corpus first restarts the container's runtime with a readable server log.

The harness daemon announces `TerminalImageCapabilities::V1` through the same
[[crates/scribe-common/src/terminal_images.rs#advertised_capabilities]] the
client calls, so it is capable by default and needs no harness-only opt-in. The
corpus restarts the server with its log redirected before creating the session
it drives. That capability is a prerequisite rather than an assertion: with
`terminal.images.enabled = false` in the container's config the live server
would treat every harness session as ordinary text and the whole corpus would
pass vacuously.

### Protocol Safety and Bounded Overflow

Two aborted control strings and one over-limit declaration have to fail in a typed, bounded way while the application text around them survives untouched.

The `malformed-recovery` fixture aborts a Kitty APC with CAN and a Sixel DCS
with SUB; both must be counted as typed failures, the `BEFORE`/`AFTER`/`TAIL`
text between them must reach the screen, and the server must not panic. A Kitty
transmit declaring 4097 pixels of width — one past the frozen ceiling — must be
refused with nothing retained, and the next well-formed image must still land,
because a bounded rejection that poisons the session is not bounded.

Graphics replies are written back to the PTY as input, so an unread success or
error report sits in front of whatever is typed next. Every command the corpus
sends therefore discards the input line first, and every liveness marker is
assembled in the shell rather than spelled out in the command, so the tty's echo
of the keys cannot be mistaken for the command's output.

### Reply Order and the SSH Hop

An application that probes and then asks for device attributes must read the Kitty result first, over a direct PTY and over SSH alike.

The probe leaves canonical mode before reading — a discovery reply carries no
newline, so a cooked line discipline would never hand it to the reader, over
either transport — and records the raw reply. Both transports must yield the
Kitty `OK` ahead of a DA1 carrying attribute `4`. An image transmitted over the
same SSH hop must decode; the decode counter rather than the placement count is
what proves it, because a login banner scrolls placements off the grid.

### Viewerless Retention and Attach

A session whose only viewer left has to keep parsing and keep its latch, and be whole when a viewer returns.

An emitter armed inside the session fires after the daemon has detached. The
detached window must still produce a decode and a placement, and the returning
viewer must find a usable session. Zero, one, and several-viewer delivery stays
in the dedicated `terminal-image-replies-sharing.sh` production-sink probe; the
live continuity pass no longer runs that complete gate a second time.

### Upgrade and Kill-switch Rollback

A hot-reload must leave the session image-capable and its scene coherent, and the master switch must stop advertising while leaving the text path alone.

Coherent means all or nothing, and the handoff seam is the only place that is
observable: the export runs with the session's reads paused and the restore runs
before the successor's reader consumes a byte, so nothing moves the grid between
them. The corpus reads both log lines and requires the restored definition and
placement counts to equal the exported ones, with `dropped_scenes=0` and exactly
one live session to make the registry-wide export counters comparable — that is
`upgrade_scene_carried: true`.

A count taken after the attach is a ceiling on that scene rather than an
equality with it, because the attach redraw and the phase's own output scroll the
24-row grid and a placement that scrolls off the top is retired by design. So the
successor is still asked to commit a read that transmits nothing, and the
placements it then reports — ones it never decoded — must not exceed what was
restored. It then requires discovery to answer again and a fresh transmission to
decode.

The switch is delivered the way an operator rolling back would deliver it —
write the config, hot-reload, keep the sessions — because only a running client
watches `config.toml` and this container has none; the in-process settings corpus
owns the no-restart runtime transition. A disabled server must answer no Kitty
probe and a DA1 without attribute `4`, still run commands, and only answer
discovery again once a capable viewer has re-latched.

### Local-only Posture

Everything before the SSH case runs with no network transport at all, so the boundary is measured before it is opened.

Every local and remote endpoint in `/proc/net/tcp` and `/proc/net/tcp6` must be
unbound or loopback at that point. The one deliberate exception is the SSH case
that follows, which is loopback as well.

### Docker Evidence Entry Point

`just e2e-func terminal-images-functional.sh` runs the whole pass and writes `test-output/terminal-images/functional.json`.

The manifest is payload-free by construction — case names, the observed upgrade
outcome, and the final counters — and the run refuses any manifest that embedded
array-shaped data. The recorded probe replies and the server log it read land
beside it.

## Native macOS Metal Parity Corpus

`tests/native-macos/terminal-images-metal.sh` is the only terminal-image corpus that runs outside Docker, on the sanctioned Apple-silicon `macos-15` runner, and the only one that can observe Metal.

It exists to answer one question the Linux harness cannot: does the supported
macOS platform advertise and reach the same image subset? It therefore repeats
the shared corpus rather than inventing a second oracle, and asserts the
platform-specific facts on top.

### The native run repeats the shared subset and adds Metal

The driver re-asserts the wrapper's runner guard before touching a Scribe
binary, so a direct invocation cannot reach a runtime call either.

It records the frozen contract's digest and the pinned application versions,
runs every in-process protocol probe against the owned fixtures — framing, IPC,
client scene and replay, combined replay, replies and capability lifecycle,
handoff, settings, state seam, server state, accounting, scheduling, transfer
lifecycle, mutations, convergence, observer parity, and both decoders — and
fails on the first non-zero probe, which is what makes the protocol claim about
ARM64 macOS rather than about x86-64 Linux only.

The pinned corpus is provisioned from the same versions and checksums
`docker/Dockerfile.visual` pins, then driven through a live native server whose
harness viewer announces the renderer subset. Steps assert the server's own
counters: the owned placeholder fixture, Chafa through Kitty and through Sixel,
gnuplot's `sixelgd`, and Yazi's answered generic Kitty query followed by a
Sixel draw, with no typed graphics failure anywhere.

The Metal phase runs the production renderer probe and requires the running
window to report the `metal` renderer, one source per production definition,
reuse across the full and cropped placements, 1-by-1 and 4096-by-1 uploads,
4097-by-1 rejection with zero `RenderImage` objects created, atlas recovery
that preserves source identities, and final-reference cleanup for every
fixture. Stages advance unattended from the render pass because the runner
cannot synthesize key events.

### Native evidence entry point

`just native-macos-terminal-images` is the only sanctioned entry point, and it runs only from the manual workflow.

Evidence lands under `test-output/terminal-images/macos/`: `metal.json` is the
machine-readable manifest, with the protocol probe evidence, the application
step counters and server log, and the sanitized renderer log beside it. The
manifest names what the native run deliberately does not cover — the SSH hop,
compared pixel captures, and an induced device loss — so review reads the gap
from the artifact instead of inferring it. See
[[terminal-images#Native macOS Metal Validation]].

## Image Performance and Resource Review

Two corpora record what terminal image support costs and gate on none of it, because clarification 7C decides performance acceptance by human judgement over recorded measurements rather than by a threshold.

Numeric performance goals are marked inapplicable for v1 under Constitution
principle 4, which still requires the hot path to be measured by a named
command. Both scripts therefore assert only two kinds of thing: that the
workload happened at all, and that the frozen numeric `ImageLimits` ceilings —
security limits, not performance goals — still reject what they always
rejected. Every duration, byte count, and pixel count they produce is written
to a manifest for `specs/020-terminal-images/performance-review.md`, which
carries the signed no-material-regression conclusion.

### Server Measurement Pass

`just e2e-func terminal-images-performance.sh` meters one live session with the image path off and then on, and writes `test-output/terminal-images/performance.json`.

The two sides of the comparison are the same session across a master-switch
hot-reload: disabled removes the graphics path from the session entirely, which
is the honest "before image support" side, and re-enabling it re-latches
through the capable harness viewer. Each side records a two-megabyte text
burst, twenty keystroke-to-echo round trips, the server's own `utime + stime`
delta, and its resident set — all read from `/proc`, since the image carries no
`procps`.

Between them runs the fixed workload the spec asks for: sixteen 256x256 direct
RGB transfers chunked at the frozen 4,096-byte ceiling, timed as one image
alone and then as a back-to-back batch, followed by the same sixteen
identifiers retransmitted so replacement growth can be told apart from
accumulation. Decode latency is measured from the PTY write to the committed
canonical decode the server's own counter reports, not to a sentinel.

The pass ends by re-proving the boundary after the load rather than before it:
a transmit declaring 4,097 pixels of width must still be refused, retain no
placement, and leave the session running commands.

### Client Frame Stability Pass

`just e2e-visual terminal-images-frame-stability.sh` runs the shipped GPUI client on a live pane and writes `test-output/terminal-images/linux/client/frame-stability.json`.

Nothing in the server pass can see a frame. This one captures six consecutive
frames of an idle window with no image and then with a scene resident, so the
window's own cursor blink lands in the baseline instead of being mistaken for
image instability, and records the largest and smallest pairwise pixel
difference of each sample. The only assertion is presence: a placement that
survives in canonical state but drops out of a frame is a defect that needs no
threshold to name.

Latency is measured where a user would notice it — from the transmission to the
first frame that paints it, polled with unfocused captures because a stable
capture costs as long as the interval being timed — and again across a scroll
that repaints the placement against a moving grid.

View resources come from the cache's own charge as it reports each upload,
never from re-deriving bytes out of definitions. Eight distinct sources are
delivered one per committed read, their peak projected charge is asserted
against the frozen per-view ceiling, and the client's resident set is recorded
beside it. A final phase delivers the same eight in one uninterrupted burst and
asserts that all eight reach the view, because a shell printing several images
in one write commits them in one read and every definition a read commits is
published; anything short of the full count is a silently lossy screen rather
than a slow one.

## Daemon

Long-lived process that maintains an open IPC connection to scribe-server, buffers per-session output and screen state, and serves CLI requests over a Unix socket.

The daemon is started with `scribe-test daemon start` (spawns itself as `daemon run`) and stopped with `scribe-test daemon stop` (sends a `Shutdown` request). The  function owns the main event loop, running a server-reader task and a command-listener task concurrently.

The daemon announces its terminal-image renderer from [[crates/scribe-common/src/terminal_images.rs#advertised_capabilities]] — the same default-on `terminal.images.enabled` switch the shipped client reads — rather than mirroring the client by hand, so the harness and the product can never disagree about what a viewer advertises. A capable announcement is what latches the sessions the daemon creates and attaches, so every script gets a graphics-capable live server by default; a script that wants the text-only path writes `enabled = false` into the container's config, which is the same rollback a user performs.

After connecting to scribe-server, the daemon sends `ClientMessage::Hello { window_id: None }` as its first message. The server then runs  which adopts any unconnected window-with-sessions instead of allocating a fresh `WindowId`. Without this, a `daemon stop` / `daemon start` cycle would leave the new daemon owning a brand-new window while the prior daemon's sessions remain bound to the prior `WindowId`, and the server would deny any subsequent `AttachSessions` request as cross-window. The reconnect e2e test exercises exactly this flow.

### Session State

Per-session data buffered in : 65 KB output ring buffer, `latest_snapshot` with 100 ms TTL, `last_output_at` for idle detection, `cwd`, `title`, `SessionStatus`, a never-trimmed `live_bytes` counter, and the replay log.

`live_bytes` is separate from the ring buffer because the buffer is capped: a trimmed buffer's length cannot place a replay frame in the session's byte order, and that ordering is what the replay bookkeeping stamps each frame with.

An `empty_output_frames` counter rides alongside it, incremented (and logged) whenever a zero-byte `PtyOutput` arrives. The byte counters cannot express that event — an empty frame moves neither of them — yet it is exactly the waste the server's [[server#Server#Sessions#PTY Reader Task|empty-frame send guard]] exists to prevent, so the harness records it separately and lets a test assert on it.

All sessions are keyed by `SessionId` inside , which also tracks workspace and session-create responses, the `window_id` assigned in `Welcome`, the most recent automation action, and terminal Beads board/write replies for active requests.

### Request Handling

Each incoming connection receives one  and returns one . Wait-type requests (WaitOutput, WaitCwd, WaitIdle, AssertExit, RequestBeadsBoard, BeadsIssueWrite) block on `Arc<Notify>` channels until the condition is met or the timeout fires.

The Beads-board wait loops through its stored-state check after either notification or timeout. A reply stored between that check and waiter registration therefore wins before the deadline error.

### Notification System

 holds eight `Arc<Notify>` channels: `output`, `cwd`, `exit`, `workspace_info`, `session_created`, `replay`, `beads_board`, and `beads_write`.

The server-reader task fires the matching channel on each incoming `ServerMessage`, waking whichever wait handler is blocked on it.

## Command Protocol

Request/response protocol between the CLI and daemon over a Unix socket at `/run/user/{uid}/scribe/test-daemon.sock` using msgpack framing from `scribe_common::framing`.

The socket path is returned by . The helper  creates a short-lived tokio runtime, connects, sends one , and receives one .

Key request variants include `RequestBeadsBoard` and `BeadsIssueWrite` alongside the session, wait, assertion, replay, and daemon-control requests.

`BeadsBoard { state }` carries the first non-loading response. `scribe-test beads-board` prints that state as JSON so a functional script can assert the real server-owned refresh without a GPUI client.

`scribe-test beads-write` sends a typed verb plus optional status and assignee
guards. Its JSON reply includes the typed result and whether the daemon saw the
post-write board push, so functional tests prove both persistence and server
convergence without a GPUI client.

`WindowId` (surfaced as `scribe-test daemon window-id`, printed by ) exists so a second process can be pointed at the daemon's window instead of claiming one of its own — the join target the shared-pane visual rig passes to the GPUI client as `SCRIBE_JOIN_WINDOW` (). It errors rather than returning a placeholder when no `Welcome` has arrived, because joining "no window" would silently reproduce the empty-window bug it exists to prevent.

### Automation Action Oracle

The daemon records the last `AutomationAction` delivered in `RunAction`, making headless CLI dispatch observable without GUI effects or discarded daemon logs.

`scribe-test daemon last-action` prints the Rust variant name, such as `NewTab`, or `none` before an action arrives. `scribe-test daemon clear-action` resets that state, so a smoke phase can clear, dispatch, then compare exact output without inheriting an earlier action.

## Session Management

Create, attach, and close terminal sessions through the daemon; each operation prints the confirmed session UUID to stdout for use in subsequent commands.

 sends `CreateSession` and prints the UUID.  sends `AttachSession` and prints the confirmed UUID.  sends `CloseSession` and expects `Ok`. All three are routed through .

The create path mints a launch id and sends it as `env_envelope_id`, and  reports it back per session. Without that id the server has no envelope to key a session's environment by, so every harness-created session was inert and no E2E could observe env persistence at all.

Both create and attach name a grid. `session create --cols N --rows N` spawns the PTY at that geometry the way a real client names the pane the session is about to fill, and `session attach <id> --cols N --rows N` drives the attach flow's pre-snapshot resize the way a tab switch does; omitting either flag keeps the older behaviour — the server's 80x24 default on create, and no dimensions at all on attach. The cell box is 1x1 on both paths, matching `session resize`, so a create and a later attach or resize at the same grid produce a byte-identical `TIOCSWINSZ`, which the kernel answers with no `SIGWINCH` at all. That is what lets a script count the signals a geometry change really costs.

The create path also sends the same `Subscribe` a real client sends, and deliberately no `AttachSessions`: the server attached this connection while it started the session, so re-attaching would only replay a terminal that has emitted nothing.

[[crates/scribe-server/src/ipc_server/tests/attach_authority.rs]] exercises a displaced creator. Only an error naming the request may arrive, never an announcement or PTY bytes, no workspace entry may survive a refused launch and its recovered scrollback must remain available for retry. A branch lookup and a control inventory that finish after displacement must not send the old connection a fresh list or control details.

## Input Simulation

Send keystrokes to a session with escape sequence expansion (`\n`, `\t`, `\\`, `\xNN`).

 converts the string argument to raw bytes before forwarding via a `Send` request.  validates the session ID, calls `parse_escapes`, and sends the byte payload.  sends a `Resize` request to change terminal dimensions.

## Wait Primitives

Blocking synchronization helpers: wait for regex output, CWD change, or terminal silence — each with a configurable timeout in milliseconds.

 sends `WaitOutput { pattern, timeout_ms }` and blocks until the daemon's regex matches the session's *visible* content: the output ring buffer is normalised before matching by stripping ANSI/OSC/CSI escape sequences and lone CRs, and the regex is built with multi-line mode enabled, so `^X$` anchors match line boundaries of what the user would see on the terminal grid rather than positions within the raw `\r\n`/escape-laden PTY stream.  sends `WaitCwd { path, timeout_ms }` and blocks until the session's CWD matches.  sends `WaitIdle { quiet_ms, timeout_ms }` and blocks until no output has arrived for `quiet_ms` milliseconds.

## Assertions

Verify screen cell content, stream shape, and how a session's child died — returning `TestFailure` (exit 1) on mismatch.

 checks that a specific cell contains the expected character; on failure the daemon includes a 3×3 neighborhood context in the error message.  waits up to `timeout_ms` for the session to exit with the expected code. Replay equality uses the stronger live `replay assert-matches` oracle below rather than an unused reference-file comparison command.

[[crates/scribe-test/src/assert.rs#assert_no_empty_output|assert-no-empty-output]] is the odd one out: it asserts about the *stream* rather than the screen, failing if any zero-byte `PtyOutput` ever arrived for the session. No screen assertion can catch that frame — it changes no cell — and the smoke suite runs it last, after phases that have driven the PTY filters, so a filter that starts shipping emptied chunks is caught by an existing test rather than a dedicated one.

Exit assertions come in two shapes because the wire keeps a terminating signal in its own `SessionExited` field rather than folding it into `exit_code`: `assert-exit` matches the code, [[crates/scribe-test/src/assert.rs#assert_signal|assert-signal]] matches the signal number. Both also fail when more than one `SessionExited` arrived for the session — the server elects a single exit path per session through one compare-and-swap, so a second frame is a real defect rather than noise.

## Screen Capture

 serializes the daemon's `ScreenSnapshot` to pretty-printed JSON for cell-level inspection.

Pixel assertions use the real GPUI window in the visual harness. The retired harness PNG renderer never exercised the shipped client, and none of its callers inspected the generated images.

## Replay Observation

The daemon inflates every `SessionReplay`, applies it to a local terminal, and keeps that terminal fed with the session's later output, so attach-path content and ordering are assertable rather than invisible.

Before this the daemon logged and dropped the frame, and assertions read `RequestSnapshot` — which the server answers from its own `Term` regardless of what it put on the wire. A replay that was late, lossy, duplicated, or never sent looked exactly like a correct one.

The receiving half mirrors a real client and reuses the server's own machinery — `build_term_config`, `ScribeEventListener`, `vte::ansi::Processor`, and `snapshot_term` — so the replayed view cannot disagree with the server for reasons that live in the harness. Applying a frame inflates its self-resetting ANSI into a fresh `Term`, then normalizes history for a possible N-1 pre-RIS payload. Later `PtyOutput` and `Resize` frames keep the view comparable to the server. Inflate failures are counted rather than fatal, matching the client.

Replayed bytes deliberately stay out of the output ring buffer. Keeping that buffer the raw live PTY stream is what lets an assertion separate "this text came back in the replay" from "this text arrived after the replay"; each applied frame instead records the session's `live_bytes` count at its arrival, which is the ordering fact the buffered-flush and paced-replay work has to check.

Three CLI surfaces read it back:

- `scribe-test replay status <session>` prints `frames`, `failed`, `live-bytes`, and a `last-frame` line carrying geometry, cursor, alt-screen flag, compressed and inflated sizes, and the live bytes before and after the frame. `--min-frames` blocks on the `replay` notifier, because the attach reply lands on the reader task and would otherwise race the next CLI invocation; `--expect-frames 0` is how a test states that a session was never sent a replay at all.
- `scribe-test replay screen <session>` prints the replayed screen as text, or writes it as snapshot JSON with `--json`, so scripts grep replayed content directly.
- `scribe-test replay assert-matches <session>` freezes the settled replayed view, requests the server's bounded whole-pane replay, and compares the two — the losslessness oracle for an attach. Legacy `ScreenSnapshot` replies remain accepted. Cursor *visibility* is excluded because the encoder deliberately leaves it hidden on alt-screen replays so the app's own output owns it.

### Replay replaces terminal state

Raw replay into blank or dirty primary and alternate terminals reproduces exactly zero or N history rows without receiver trimming, resets stale margins and modes, and leaves omitted malformed cells blank.

### Tab cells replay as content

`roundtrip_tab_cells_are_not_reexecuted` in `crates/scribe-server/tests/replay_roundtrip.rs` proves tab-indented rows survive the replay round trip.

It requires zero synthesized history, an unchanged visual grid (the stored `'\t'` marker degrading to the space it painted as), and no raw tab bytes in the encoded stream — the oracle for [[common#Common#Session Replay#Control chars in cells replay as spaces]].

## Terminal Client Singleton

Unit checks cover terminal-client launch gating, authenticated restore-child focus transport, bounded cleanup, stale-owner recovery, and flavor-scoped paths without starting a Scribe runtime process.

Socket fixtures use short `/tmp/sf-*` paths so they stay below macOS's `sun_path` limit regardless of the runner's configured temporary directory.

### Plain local launch owns the singleton

Only a plain local launch acquires the terminal singleton; restore children, explicit joins, and remote or LAN dial launches bypass it.

### Duplicate launch sends focus without waiting

A second acquisition returns while the primary is alive and writes one focus command instead of waiting for the primary's advisory lock.

### Dead owner socket is reclaimed

A socket inode left by a dead owner is removed and rebound so the updater's one replacement client can open normally.

### Focus command reaches the owner

The primary's same-UID listener forwards a focus command to the GPUI receiver that raises the owner's most-recent terminal window.

### Broker activation receipts stay ordered

Owner and restore-child positive activation receipts replace one broker winner in receipt order, including when child authentication completes after a newer owner receipt.

### Owner replacement resets external recency

A newly constructed singleton-owner broker starts with the owner target and no sequence inherited from the previous owner.

### Stale external winner falls back to the owner

Pruning affects only the matching failed restore-child generation and changes that winner to the owner's recent terminal target.

### Restore-child activation acknowledgement reflects GPUI success

An endpoint returns `Activated` only when GPUI accepted activation of its current recent terminal handle; an unavailable handle returns a typed rejection.

### Client paths stay flavor scoped

The terminal lock and focus socket share the server socket's flavor runtime directory and use distinct `client.lock` and `client.sock` names.

### Focus endpoints stay short and flavor scoped

Stable and dev generations produce the same short strict-prefix filename under different flavor runtime directories, preventing cross-flavor endpoint discovery.

### Legacy focus frame stays byte compatible

The existing focus writer still emits the exact newline-delimited JSON bytes older singleton owners accept.

### Typed focus transport frames round trip

Activation announcements, activation requests, and endpoint results retain their generation, endpoint, and window identity through newline JSON framing.

### Malformed focus transport is rejected

Malformed, truncated, unknown, and oversized singleton frames fail parsing instead of becoming an activation event.

### Peer claims fail closed

Peer decisions reject wrong UID, invalid PID, wrong executable, wrong flavor, and a process without the required `--restore-child` role.

### Endpoint path and generation fail closed

An announcement naming another generation's path and a request carrying another generation are both rejected before activation.

### Focus endpoint permissions are private

Binding a restore-child endpoint leaves its parent directory at 0700 and its socket inode at 0600.

### Focus endpoint reads time out

A connected endpoint that sends no result returns a typed timeout at the 100 ms transport bound.

### Timed focus connects preserve descriptor flags

The bounded connector sets `FD_CLOEXEC` without platform-specific socket creation flags, uses nonblocking mode only during the connect, and returns a blocking stream.

### Crash debris cleanup is bounded and conservative

The strict-prefix cleanup removes a proven-dead endpoint while preserving a live endpoint and unrelated runtime socket.

### Orderly cleanup preserves a replacement generation

Dropping an old endpoint does not unlink a replacement socket that now occupies the same path with another inode.

### Legacy acquisition ignores focus endpoint debris

A rollback-style client still acquires `client.sock` when strict-prefix focus endpoint debris exists beside it.

## Server Process Control

Start, stop, and hot-reload the scribe-server process from tests using PID-file tracking and socket polling.

 spawns `scribe-server`, writes its PID to `/run/user/{uid}/scribe/scribe-server.pid`, then polls until the server socket appears (5 s timeout).  reads the PID file, sends SIGTERM, waits up to 3 s, escalates to SIGKILL if needed, and removes the PID file.  launches `scribe-server --upgrade`, waits for the old process to exit (10 s timeout), polls for the new socket, and updates the PID file.

## IPC Client

Thin async wrapper around the `scribe_common::framing` layer for sending `ClientMessage` and receiving `ServerMessage` over the server's Unix socket.

 opens a `UnixStream` to the server socket path.  encodes and writes a `ClientMessage` over the write half.  reads and decodes a `ServerMessage` from the read half. The daemon's `run` function uses these to maintain its persistent server connection. See  for message types.

## Test Lifecycle

Typical end-to-end test pattern using the `scribe-test` binary as a shell-scriptable harness.

```
# Start infrastructure
scribe-test server start
scribe-test daemon start

# Create session and capture ID
SID=$(scribe-test session create)

# Drive the session
scribe-test send "$SID" "echo hello\n"
scribe-test wait-output "$SID" "hello" --timeout 3000
scribe-test wait-idle "$SID" --ms 200

# Assert and capture
scribe-test assert-cell "$SID" 0 0 'h'
scribe-test snapshot "$SID" out.json

# Cleanup
scribe-test session close "$SID"
scribe-test daemon stop
scribe-test server stop
```

### Smart Selection Manual Verification

Smart Selection combines runtime manual scenarios with focused GPUI settings-editor unit coverage.

The editor tests dynamic field routing, rule/action mutations, selection clamping, cursor-contained regex preview, invalid-regex feedback, and disabling a rule without discarding its invalid draft.

Manual coverage lives in `specs/002-smart-selection/quickstart.md`: configure quad-click and double-click activation, verify default matches for words, namespace identifiers, paths, quoted strings, include paths, URIs, Objective-C selectors, and emails, edit and restore rules in Settings, and confirm context-menu actions execute only after explicit menu selection.

## Installer Script Regression Harness

Offline shell harness for Debian `postinst` behavior so packaging regressions can be caught without touching the live user session.

`tests/install/postinst-regressions.sh` sources only function definitions from
`dist/debian/postinst`, then tests fixtures without a live user session. It
checks zombie client exits, that stopping a remote window records exactly the
lines of `tests/install/fixtures/remote-reopen-record` (the fixture the
client's own reopen test reads) while a local client leaves no record, that a
client taking two seconds to flush after SIGTERM is allowed to finish while one
that ignores SIGTERM is ended by SIGKILL, that three such clients cost one
stop window rather than three, that a client list rewritten to `-1`, `1`,
shell syntax, an oversized number and another process of the same user gets
only the real client signalled (with `kill` wrapped so the case sees every
signal and forwards none that would be dangerous), that the list is read as
numbers from a regular file only, the order of `cold_restart_server`'s
steps against stubbed `systemctl`, `pkill` and `pgrep`, and the Vulkan-less upgrade guard, which must ignore a client copy left in the user's state directory or reached through a symlink and restore only from the root-owned stash: a failed probe
restores the preinst stash, leaves a running session alive, emits a warning,
and disables relaunch. A simulated short copy in `preinst` must leave neither
an incomplete stash nor a previous upgrade's backup available for restore.
A short copy during restore must leave the installed executable intact.
The purge helper removes the backup and a temporary copy in a fixture stash,
but never follows a symlink to that directory.
A successor that reported readiness and then exited, became a zombie, lost its
PID to another process or died while the predecessor was being retired must not
count as a success, and a launch that returned no PID must fall back to a cold
restart. A partial restore, from the status file or the log, must report its
counts, keep the successor running and relaunch the client.
A stubborn predecessor fixture records the real PID,
start time, and executable hash, then requires the bounded retirement helper to
escalate and remove that exact process without treating its survival as a
successful handoff; a mismatched executable hash must remain unsignalled. The
harness also drives `spawn_upgrade_server` against a fake
server that keeps writing after its bind-ready line, then runs
`cleanup_upgrade_state` and asserts the successor's stdout still resolves to
the state-dir `upgrade.log` — `readlink` reports `(deleted)` if the log was
unlinked underneath it. `just test-install-vulkan-guard` runs the harness in a
disposable Debian container. The same offline fixture runs both AI-hook
installers the way their callers do, with `--hook-source` and no
`SCRIBE_INSTALL_PREFIX`, requires unmatched Claude and Codex `SessionEnd`
registrations and Codex's trusted-hash state, then drives malformed payloads
through both adapters with a failing `python3` shim to prove each emits
`state_cleared` without parsing the payload. A second Claude run passes a
relative `--hook-source=dist` and requires every registered command and the
`statusLine` to name the absolute `dist` directory, while a run with neither
flag nor variable must fall back to a packaged location. The two installers
are deliberately two files rather than one sourced helper, since any packaging
list that missed the helper would fail every install at `source`; instead the
harness requires their three shared blocks (the `--hook-source` parsing, the
Python prelude with its runner, and the agent-skill install apart from its
heading, skill directory and closing message) to be identical. `tests/install/codex-config-fixtures.py`
then runs the Codex installer over every directory in
`tests/install/fixtures/codex/`: a starting `config.toml`/`hooks.json` pair and
the pair it must leave behind, covering a fresh directory, a trusted third-party
hook in each config shape, both pre-consolidation layouts, each legal spelling
of the features table, a commented header, a `\U0001F600` project key, the duplicate table older
installers appended, and multiline basic and literal strings containing mock
feature, hook and trust entries. Unsafe edits must leave both files untouched.
The second install must keep both files' inode and mtime. On Python 3.11+ the
harness repeats the fixtures with `tomllib` hidden from the installer; it uses
the real parser to check that both modes produce valid TOML, keep everything outside
`[features]` and `[hooks]`, and point every trust entry at the hook it names.
`tests/install/mixed-hook-groups.py` installs twice over groups that mix Scribe
and user handlers, for Claude and for Codex's JSON, TOML array and nested TOML
forms, the TOML ones also without `tomllib`. User handlers, matchers, order and
trust decisions must survive, documented events and metadata Scribe does not use
must not block the install, and an unsupported layout must leave both files alone.
The same cases cover disabled hooks with missing JSON, retries with only one of
the two files published, stable group and handler positions, refusal on ambiguous
obsolete slots, separate decisions for identical commands, custom
`Interrupt` bindings, and comments on state headers, in arrays and before tables.
They also check spaced bundle paths, CRLF, links to configuration and skill files,
and interrupted migration through a linked `hooks.json`.
Beads diagnostics run with a sanitized PATH,
proving lookup finds the target user's executable `~/.local/bin/bd` without
running it; a forced miss must remain nonfatal and explain that boards stay
hidden until `bd` is installed.

Both one-shot migrations that `postinst` runs as root on every configure are
pinned too. The prompt-bar colour migration must leave a config without the
legacy key untouched down to its inode, rename a lone `prompt_bar_bg` while
keeping value comments and file mode, re-mix an old two-colour override through
the documented formulas, drop the legacy key beside its replacement, and leave
an unparseable value alone. The workspace-notes cleanup must delete only
`workspace_notes.toml` and its `.tmp` siblings, be idempotent, and refuse a
state directory that is a symlink.

A symlink case plants a link to a victim file at the runtime-generation stamp,
the restart-required flag and `upgrade.log`, and a link to a victim directory
at the state directory itself. Each write must leave the victim's content,
mode, owner and mtime untouched and end with a plain file of its own at the
name; a dangling link must not be followed into a new file, the successor's
stdout must be the replaced log, a symlinked state directory must be refused,
and one owned by another uid must not count as safe.

The last block drives `upgrade_running_server`, the `configure` path for a
server that is already running, the way dpkg does: under `set -e`, against a
fixture state directory, with `systemctl`, `pgrep`, predecessor retirement, the
cold restart and the client relaunch replaced by stubs that record their calls.
An unchanged binary and runtime must leave the server alone, and tell the updater
of no failure, while a changed client is still relaunched; a ready successor must retire the captured
predecessor, record the runtime generation and never be signalled; a failed
handoff under the updater's defer flag must stop only the successor and leave
the old server and its clients untouched; and the same failure with no old
server left must cold-restart without asking.

Further cases pin the hot-reload outcomes of
[[server#Server#Handoff#Installer status file]]. A successor that logs nothing
must be accepted on the status file alone. One that writes `committed` and
never `ready` must still be alive after both waits, with no cold restart, no
client stopped, the predecessor retired and a degraded report naming its PID;
the same holds for a binary without a status file once its log shows
`handoff received`. A status file naming another PID must neither count as
ready nor shield an uncommitted successor. A successor that dies after
committing is replaced by a cold restart. `stop_uncommitted_upgrade_server`
must refuse a successor whose commit landed late, ignore a symlinked status
file, and stop only a successor with nothing to its name. A ready marker or
log left by a dead process cannot authorise success; a zombie and a mismatched
process start time also fail the check. With either readiness source a partial
restore reports the surviving count, keeps the server alive and relaunches
clients without claiming a complete restore.

Two cases use a successor that turns ready only once the old server is gone,
as one blocked on the singleton lock does, and retire a real captured process.
With the grace period at 2 s and the restore timeout at 120 s the upgrade must
end ready, with clients relaunched, in a few seconds and with one retirement.
With the restore timeout shorter than the grace period the final retirement
must be followed by a second look that promotes the outcome to ready. A
successor whose commit lands as it is being stopped must be waited for and end
as a normal hot-reload.

A successful hot-reload and a cold restart with no old server left must each
remove the updater's `update-defer-cold-restart` flag.

The stop itself is driven with `kill` wrapped to record every signal. A
successor with no marker must receive exactly SIGSTOP then SIGKILL. One whose
`committing` or `committed` marker appears between the last look and the stop
must receive SIGSTOP then SIGCONT, stay alive and not be left stopped. A PID that
goes to another process, while the log is read or once it is frozen, must receive
nothing further. A
successor that only reached `committing` by the end of both waits is left
running while the old server is not retired and no generation is recorded, the
updater's defer flag must be swapped for `update-takeover-unconfirmed` and never
for `update-restart-required`, and
one that dies after `committing` is replaced by a cold restart.

## AI Hook Helper

Focused transport tests pin the short-lived helper's delivery contract without requiring an AI provider process.

### Pi uses the generic hook schema

`scribe-hook-helper --provider=pi --event=state_changed --state=processing` resolves the stable Pi provider id and builds the same typed `StateChanged` payload as the existing providers, without adding a Pi-specific transport or event variant.

### Sender lifetime protects macOS peer credentials

The helper writes one complete hook frame but remains connected until the server closes, preventing macOS `getpeereid` from racing an already-exited sender while retaining the bounded no-reply protocol.

### Packaged helper waits for server close

The Docker functional harness drives the staged release helper against a stub Unix peer and proves the real process stays alive after its complete frame is read, exiting only after the peer closes.

### Mirror stream bridges pipes and socket

The helper's `--event=mirror_stream` mode, driven as the Pi extension drives it, carries JSON lines on its pipes and framed messages on the socket in both directions.

`scribe-hook-helper --provider=pi --event=mirror_stream` opens one connection whose first frame is `MirrorStreamAttach` for `SCRIBE_SESSION_ID`, writes the server's `MirrorViewport` and `MirrorScroll` to stdout as the JSON lines `{"cols","rows"}` and `{"scroll"}` while ignoring other server traffic, turns each `{"cols","rows","frame"}` line on stdin into a `MirrorFrame` carrying that grid and the frame's bytes, and exits 0 silently when its stdin closes ([[server#Tab Mirror Streams#A stream and its viewer are paired per session]]).

### Shipped adapters speak the helper's vocabulary

Every failure on the hook channel is exit 0 with no output, so each spelling a shipped script can send is checked against what the helper and the PTY parser accept.

`crates/scribe-hook-helper/tests/adapters.rs` runs `sh dist/ai-hook-{claude,codex}.sh <event>` against the built helper with a hook document on stdin, a sandboxed `HOME`, `XDG_RUNTIME_DIR` and `XDG_CACHE_HOME`, and a listening socket, then compares the decoded `HookEvent` sequence for every event name the two installers register plus the two pre-consolidation Codex names. It requires `python3`, repeats the Codex cases with a failing `python3` shim to pin the field-free fallback, checks that a non-null `subagent` delivers nothing, and fails when an installer registers an adapter event with no case. Each run must also exit 0 with empty stdout and stderr.

The helper's unit tests scan `dist/` for literal `--event=`, `--provider=` and `--state=` values and scan `dist/pi-extension.ts` for its `EventName` union and state literals; each must parse. `crates/scribe-pty/src/metadata.rs` does the same for every `1337;<payload>` literal under `dist/shell-integration/`, which must produce a metadata event.

## Pi Provider Compatibility

Unit and transport tests pin Pi's shared provider boundary and every mixed-version fallback before provider-specific lifecycle installation is involved.

### Provider identity and config

Pi's stable identity, session-file resume argument, and independent default-on config gate are fixed across common types.

Its id is `pi`, display name is `Pi`, binary is `pi`, and named-MessagePack serde identity is stable. Pi belongs to the user-visible provider list and resumes with `--session`; only the synthetic `System` provider has no resume arguments. `terminal.pi_integration` can disable Pi alone and never enables the synthetic `System` provider.

### Local capability negotiation

Mixed local client/server generations never exchange a Pi enum the older peer cannot decode.

Old `Hello` and `Welcome` maps default `pi_provider` to false, while old schemas ignore the new field. The compatibility helper selects structured fresh Pi metadata for a capable peer and `ShellTool::Pi` for an incapable one. The server withholds live Pi-only frames from an old client, downgrades `SessionList`, and resumes structured delivery once capability is enabled.

### Background wait compatibility

A client that did not advertise `Hello.ai_background_wait` never receives a `WaitingForBackground` it cannot decode.

The server's per-connection output sink reports the state as `Processing` in both a live `AiStateChanged` and a `SessionList`, then delivers it unchanged once the capability is recorded.

### One classification of AI frames

Which server frames carry an AI provider or state is written once, beside `ServerMessage`, and both downgrades read it.

`every_frame_carrying_ai_values_is_classified_once_for_both_downgrades` in `protocol/tests/agent.rs` takes the five carrying frames, each as Pi in a background wait. It requires `carries_ai_metadata` to name them, the Pi downgrade to withhold the four live frames and rewrite the session row, and the background-wait downgrade to leave only `Processing`. A frame with no AI values passes through both untouched. The exhaustiveness itself is the compiler's: see [[protocol#Protocol#Local Compatibility Shims#AI value downgrades]].

### Remote and handoff version gates

Remote protocol v8 returns the existing typed incompatibility refusal to a v7 peer. Handoff state carrying Pi AI state or a Pi provider hint declares v8; a v8 receiver accepts v6-v8 senders, while v6/v7 receivers reject v8 before acknowledging.

### Fresh restore from legacy records

A legacy `ShellTool::Pi` snapshot stays readable and restarts Pi fresh, because it never recorded a session file.

Fixtures retain legacy `ShellTool::Pi` snapshots and require
[[crates/scribe-client/src/restore_replay.rs#promote_pi_replay_launches]] to
upgrade them only after capability negotiation. The replay keeps launch identity
and CWD but emits `AiResumeMode::New`, no conversation id, and exactly zero Pi
resume arguments. A peer without Pi support leaves the legacy record unchanged.
A structured record that names a session file replays as a `Resume` of it; see
[[client#GPUI Client Spike#Cold Restart Restore#Snapshot survives rebuild round trip]].

### Installation, repair, and rollback

Package regressions prove Scribe can repair its own global Pi extension without clobbering user files.

`tests/install/postinst-regressions.sh` covers fresh mode-0644 installation,
identical-content no-op, atomic replacement of stale marked content, readable
refusal of unmarked files and every symlink or non-regular collision, and
sibling preservation. Package payload checks belong to the
package extraction and release jobs rather than source-text greps here.
Startup and settings tests require repair only while enabled and only once on a
false-to-true transition; disabling leaves the installed file available for a
later rollback reversal.

A live development-package smoke verifies the installed source, not only the
repository copy: starting `scribe-dev` must report an up-to-date managed target,
the packaged and user-scope extension hashes must match, the extension harness
must pass against that target, and a real Pi tab must inherit the development
helper and socket. Interactive input must paint the shared processing tab and
pane indicators, and closing the tab must terminate Pi cleanly.

### End-to-end Pi recipes

Focused recipes compose the host extension oracle with disposable server and real GPUI surfaces.

Run the complete Pi acceptance set with:

```bash
just e2e-func-ai-launch-smoke
just e2e-func-pi-ai-lifecycle
just e2e-visual-shared
just e2e-visual-settings-entry
just e2e-visual-multi-window-restore
just test-install
lat check
```

`tests/e2e/func/ai-launch-smoke.sh` proves zero argv, project-root CWD,
helper discovery, negotiated tracked launch, legacy fallback, the
`--session <file>` resume argv, and tab exit.
`tests/e2e/func/pi-ai-lifecycle.sh` drives the real helper path through
Processing, prompt/task events, stop classification, Error, rounded context,
clear, abrupt exit, and old-client filtering; its recipe first runs the
extension harness below, which also proves no `PermissionPrompt` and child
suppression. `tests/e2e/visual/ai-indicator.sh` proves shared enabled/disabled
chrome, `tests/e2e/visual/settings-entry.sh` proves keyboard access, and
`tests/e2e/visual/multi-window-restore.sh` proves a cold replay reopens the
session file the Pi tab reported, and then the resume command Pi itself
reported; see [[test#Test Harness#Program Resume#End-to-end program resume]].

## Program Resume

Unit, real-shell, and end-to-end tests pin the terminal side of the [[server#Server#Program Resume|Program Resume Protocol]]: what is believed, what is kept, and what is ever run.

### Reports are verified before they are believed

The specification's own example reports verify against their published `mac`s, and every way a report can fail lands on the outcome the protocol assigns it.

A set and a clear produced by Pi 1.11.0's own encoder verify too, with flags and a `cwd` holding a space, so interoperability with the program this exists for is pinned and not inferred.

A wrong, missing, or misplaced `mac`, another pane's token, a `time` outside the 60-second window, and a missing `time` are ignored and change nothing. A report that verifies but is malformed is rejected with its owner's pid: a relative program or `cwd`, both or neither of `argv` and `clear`, an unimplemented `need`, a repeated key, an empty or flag-like program, bad base64, incomplete padding, and a newline inside an argument. Unpadded base64 and unknown keys are accepted.

### Records follow their owner

A session's record tracks the reports and the life of the process that made them.

A report that proves nothing leaves even the command the session was launched with in place; the first verified one retires it. The owner's directory stands in for a missing `cwd`, one owner keeps one record, an older report cannot replace a newer one, a rejected report drops the owner's record, and a report naming a dead or foreign process is not kept. A record survives its owner's exit for the two-second grace and no longer, and the clock restarts if the owner is seen alive again.

A descendant's record is never chosen while its ancestor's is kept, whichever reported first, and clients are told only when the choice changes. A repeat report made after the process between them exited does not lose the ancestor. The descendant's record is chosen again once the ancestor's is cleared, rejected, or swept; a recycled pid is no ancestor, and unrelated owners are still chosen by age. A real child process reads its parent and grandparent, nearest first, with their identities, and one whose name the kernel cut inside a character is still read.

### A resume command reaches the shell as data

The argv built for each shell is a fixed command text, the arguments follow it or wait in a private file, and real shells run it without evaluating any of them.

The shape test fixes the text for bash, zsh, and fish and checks that the last two keep the restore-delta preamble, that Nushell and PowerShell get no argument on their command line, and that an unrecognised shell gets no argv at all. A launch under Nushell or PowerShell stages the argv as JSON in a file only its owner can read, drops the integration script, and starts a plain shell when the file cannot be written.

The real-shell test runs all five shells, when installed, against a startup file that exports a variable, shadows the program with a function, and shadows words the command text could be broken with (`exec`, `command`, `exit`, `open`, `rm`, `Get-Command`). The program on `PATH` must still run after that file, receive `$(touch pwned)`, `a; b`, an empty argument, quotes, `-x`, `*`, `~`, `~/x`, `[ab]*`, a backtick, a backslash, a non-ASCII letter, and a date exactly as given, and end the shell with its own status 7, with no file created. For Nushell and PowerShell the program must not see the file variable, a second run must fail because the first consumed the file, and a missing program must fail too. Zsh, fish and PowerShell also get a staged restored environment, whose value must beat the startup file's and whose file must be gone.

A starting server removes argument files past their day and leaves newer ones for the shell that may still be reading its startup files.

### Only a trusted command is resumed

A replayed command runs when a trust rule names it and starts a plain shell in every other case, never the AI launch sent beside it.

The first local Hello picks up a revocation made without a watcher; a remote Hello does not. A local reconnect with equivalent settings leaves the session defaults epoch unchanged: it does not run the fanout that expires clipboard grants. A replay admitted under the old policy starts a plain shell if the file is revoked, malformed, newly blank or removed by the time the environment is ready and the launch is prepared.

The default policy trusts what a plain Pi reports and gives the launch a provider hint and the reported directory. An extra flag, another program, a vanished directory, a disabled policy, and a shell that cannot take data each leave no record, no provider hint, and no AI origin. A pane gets a 64-character token only where a report could later be honoured and an empty one otherwise, never the same twice. Config parsing keeps defaults for keys a table does not mention, a user list replaces the default rule, and `*` covers exactly one argument.

### Only capable clients are told

`ResumeProgramChanged` is withheld from a connection that did not advertise `Hello.program_resume` and delivered once it has.

An older client cannot decode the variant, so sending it during a server-only upgrade would break a running window.

A remote connection is not served the capability whatever it advertised, and a session list names a session's command to this machine and leaves it out for a remote peer.

### A remote peer cannot replay a resume command

A `CreateSession` from another machine that carries a resume command starts a plain shell.

The command and every launch intent beside it are dropped, the launch id is kept, a local replay is untouched, and a remote create without a resume command is left as it was sent.

### The wire additions are additive

Each field and frame Program Resume added leaves the bytes of a peer that does not use it unchanged, and a peer that predates it reads past it.

A `Hello` that does not announce `program_resume` writes the handshake bytes pinned before the field existed; announcing it adds one pair ahead of `binary_output` and moves nothing else. A `CreateSession` without a replay re-encodes byte for byte through the schema that predates the field, and one with a replay round-trips its arguments, quotes and an empty one included, and still decodes there. `ResumeProgramChanged` round-trips with and without a command and carries no AI metadata. A `SessionList` row writes no key without a command and round-trips one. The golden wire fixture pins all four as records of their own: `local_hello_program_resume`, `create_session_resume_program`, `resume_program_changed` and `resume_program_cleared`.

### A handoff keeps the token and the command

A session restored from a handoff has the token and the command its predecessor held, and hands both on again.

On the wire the state is one more named key: a session record from a sender that predates it decodes to a pane with no token, a receiver that predates it ignores the key, and adding it asks for no newer handoff version. A record's ancestors are additive in the same way: a record without them decodes to none, and a receiver that predates them reads the rest.

### End-to-end program resume

`just e2e-func func/program-resume.sh` drives the protocol against a real server, and the visual restore test proves the whole cold-restart loop.

Both run as root in the container, so both turn `allow_root` on before the server that spawns their panes starts: the functional script restarts the server onto the file it writes, and the visual one seeds it through its `# e2e-config:` header. Disk edits alone cannot grant permission. The functional test also revokes trust on disk without notifying the server and requires the previously accepted command to open a plain shell instead.

`tests/e2e/bin/osc7577-report` reports a command with the pane's token the way a real program does and stays alive as its owner. The functional script requires a distinct 64-character token per pane, a verified report to reach the client with a space-bearing and an empty argument intact and the reporter's directory as `cwd`, the record to disappear after the reporter is interrupted, and a report signed with another token to change nothing. It then replays a trusted command and requires the `pi` stub to receive an argument holding `$(...)` as one untouched argument, and replays two untrusted ones and requires a plain shell with nothing run. `scribe-test session resume-program <id>` prints the command the server last reported; `session create --resume-argv <arg>` (repeatable) sends the replay.

`tests/e2e/visual/multi-window-restore.sh` phase 6 is the app-level oracle: the `pi` stub reports `pi --session <id>` over OSC 7577 from a restored tab, and the next cold restart must launch exactly that command in place of the session-file fallback phase 5 proves.

## Pi Extension Harness

`just e2e-pi-extension-harness` drives the real
[[server#Server#Hook Channel#Pi Extension Adapter|Pi adapter]] against a fake
Pi API and a fake helper, proving the emission contract without Pi, Scribe, or
a server.

The harness imports `dist/pi-extension.ts` directly and hands it a stub
`ExtensionAPI` that records handlers, so every assertion is against the shipped
source rather than a copy. `SCRIBE_HOOK_HELPER` points at a script that appends
a start and an end record — argv, stdin, pid, and timestamps — to a log, which
is what makes ordering, serialization, and payload shape observable. It runs on
the host rather than in a container because it needs a Node runtime the E2E
images deliberately do not carry, which is also why it stays out of the
`e2e-all-func` inventory that maps executable `*.sh` only.
[[test#Test Harness#Pi Provider Compatibility#End-to-end Pi recipes|`e2e-func-pi-ai-lifecycle`]]
runs it first, so the extension half is proven before the live server half is
allowed to depend on it.

Two assertions run across every event the whole run produced, not per case: the
argv is always exactly `--provider=pi`, a lowercase `--event=` drawn from the
eight known names, and `--payload-stdin` with parseable JSON behind it; and no
payload ever carries `permission_prompt`, the state Pi cannot observe.

A third replays every distinct recorded invocation through the real
`scribe-hook-helper` when one is built (`SCRIBE_REAL_HOOK_HELPER`, else the
workspace's `target/debug` or `target/release` binary) and requires each to put
a frame on a listening socket, since that is the only place a rejected event
shows. With no binary the replay is skipped with a notice, or fails under
`SCRIBE_REQUIRE_REAL_HOOK_HELPER=1`.

### Startup and duplicate guard

A second load of the extension registers no handlers, and the first load's
`session_start` clears the task label before it announces `idle_prompt` — the
order that leaves a reattached pane without a stale label.

The first load also sets an unset `PI_CLIPBOARD_OSC52` to `1`
([[server#Server#Hook Channel#Pi Extension Adapter#Clipboard over a remote attach]]).

### Session file for cold restart

A `session_start` whose session manager names a session file puts that path on
every later state edge as `conversation_id`, on `session_stopped` as well as
`state_changed`.

A relative path, one past the 256-character cap, one holding a control
character, and a session with no file each start a session whose edges carry no
`conversation_id` at all, so Scribe never restores a path it would have altered.

### Input sources and order

Interactive and RPC input each emit processing, prompt, and task label in that
order, while `source: "extension"` emits nothing at all.

The prompt fixture leads with a blank line and a `/reload` line and carries a
semicolon and a control character, so it also pins the label normalization the
adapter shares with Codex.

### Shared questionnaire wait

The fake Pi API opens a questionnaire through its shared event bus.

`rpiv:ask-user:blocked { active: true }` changes Processing to WaitingForInput
before the tool settles. Both answer and cancellation emit `{ active: false }`
and restore Processing. Null, missing, string, and numeric `active` payloads
produce no helper events, and the adapter imports no questionnaire package.

### Retry and settle behavior

A duplicate `agent_start` after a captured input does not double the processing
event, a settled turn reports the retained assistant text for the server's stop
classifier, and an error stop reports `error` instead.

The three context readings — 49.6, 100.6, and -4.8 — prove rounding and the
0-100 clamp.

### Mid-run context and compaction

Regression for a gauge stuck at 97% through an auto-compaction: one run with
four `turn_end` readings — 96.8, 97.2, null, 11.5 — then a settle at 11.5
emits exactly `[97, 12]`.

96.8 and 97.2 round to the same 97 and are not repeated, the null reading Pi
returns right after compaction is skipped, and the settle does not resend the
12 the last turn already reported.

### Background subagent activity

A settled parent stays Processing while background subagents run, using the
owner's version-1 fleet count rather than counting lifecycle events.

The harness requires read-only status requests, coalesces event bursts, and
verifies that active work starts no polling timer. Questionnaire waits take
precedence over fleet changes, and an empty fleet cannot stop a parent that
resumed processing. Once both parent and fleet settle, the retained assistant
message reaches the normal stop classifier, or the latest error is restored.

The ready event and a reloaded adapter's startup restore already-running work.
Late replies and malformed fleet snapshots cannot change state, and shutdown
removes liveness listeners so pending replies or later events emit nothing.

### Background task wait

A settled parent with running pi-background-tasks work reports `waiting_for_background` when a task will wake it and `waiting_for_input` when none will, holding its reply back from the stop classifier until the work ends.

The fake owner answers read-only `status` requests with a suite that will wake the agent beside a server started with `triggerOnCompletion:false`, and the pending wake-up wins. Completion keeps the background wait until the wake-up `agent_start` reports processing, without a settled flash in between. That turn's settle then waits on the user while the server runs, even when a repeated terminal frame for the delivered task arrives, and the server stopping hands the retained reply to the classifier. A task that finishes mid-run cannot hold the next settle, and foreign or failed replies start no wait.

### Malformed messages and no polling

A null message and a message whose content array holds junk are both absorbed
without throwing and without emitting; the settle that follows still reports,
with empty text.

The harness also counts `setInterval` calls and requires zero, since a polling
adapter would keep waking a machine that is doing nothing. It pins exactly one
`tool_call` handler, the issue-focus observer below — the adapter must never
turn a tool call into a permission event.

### Issue focus from a claim

A `bd … --claim` seen through `tool_call` emits one
[[server#Server#Hook Channel#Focused issue events|`issue_focused`]] event
carrying just the claimed id, and the handler returns `undefined` with
`event.input` unchanged — observation must not block or rewrite the tool.

The recognised forms cover a chained command with an env prefix and an absolute
helper path, and a global flag before the verb. The rejected set is the load
bearing half, because a false positive halos the wrong issue: a `bd` command
without `--claim`, the same claim quoted inside a `git commit -m`, a bare
`echo --claim`, a `bdx` lookalike, an empty and a non-string command, an absent
command, and the identical claim under a non-`bash` tool. It also pins that an
`--actor codex-implement-ready-run-…` value is never mistaken for the id.

### Callbacks do not await the helper

Against a helper that sleeps 500 ms, an ordinary callback returns `undefined` in
under 25 ms and the helper still runs. A handler that awaited its own emission
would add the helper's latency to every Pi turn.

### Serial queue cap

One hundred events queued at once produce exactly 32 helper invocations, and the
log's strict start/end/start/end pid alternation proves the next child waits for
the previous one to close.

The cap is what stops a runaway event source from forking without bound.

### Generation-cancelled shutdown and reload

With forty events queued behind a slow helper, shutdown returns in under 250 ms
having emitted only the in-flight event and `state_cleared` — the backlog is
discarded by generation rather than drained.

Loading the extension again then registers and emits normally, proving shutdown
released the global slot.

### Tab reference paste markers

A bracketed paste of tab references collapses to `[scribe-tab N]` markers, and the patched editor expands them back and segments each one atomically.

A repeated reference reuses its number. An unknown number stays literal. Plain pastes, unbracketed input, and a focused non-editor pass through untouched, and shutdown removes the listener.

### Tab reference links

The Markdown transformer turns only bare references outside code and link syntax into autolinks. The wrapped `openUrl` sends tab references to `scribe action focus-session` and every other link to Pi's opener.

A failing CLI produces one notice, and shutdown restores Pi's opener.

### Mirror rendering on the installed pi-tui

The mirror render runs against the pi-tui of the Pi on `PATH`, the one package
that can say whether the patches still fit it. Without a Pi the check is
skipped and the harness prints that it was.

A resolve hook points the extension's `@earendil-works/pi-tui` import at that
package, a real `TuiAltScreen` draws to a recording terminal, and a stand-in
for `scribe-hook-helper --event=mirror_stream` relays viewport commands and
records the frames. See
[[server#Server#Hook Channel#Pi Extension Adapter#Mirror rendering]] for the
rules being pinned:

- pi-tui's prototype methods are the shipped ones until a mirror opens and
  again once it closes.
- An open mirror receives frames tagged with its own grid, and scrolling it
  leaves the tab's scroll position alone.
- A click on a container whose child was replaced while the patches were in
  reaches the new child. This is the dead-prompt regression from
  [the incident](../docs/solutions/runtime-errors/pi-tui-method-copy-froze-click-routing.md).
- The tab keeps drawing content changes while mirrored, the `contentChanged`
  regression.
- A frame input the test adds to `doRender`, read and cleared by each render,
  is still set for the tab's render after the mirror's, so the guarantee does
  not depend on Scribe knowing the field's name.

### Absent environment, child suppression, and missing helper

No Scribe environment registers no handlers, and `PI_SUBAGENT_CHILD=1` registers
none even with the environment present.

A `SCRIBE_HOOK_HELPER` pointing at a path that does not exist still lets
`session_start` return normally while emitting nothing.

## E2E Recipe Contract

Docker E2E recipes default to portable software rendering and keep test sources immutable, while explicit image and environment parameters support focused diagnostics.

`just e2e-func <script> image=<tag>` and `just e2e-visual <script> image=<tag>` select a prebuilt release or debug image. Both recipes pass through `TEST_TIMEOUT`, `RUST_LOG`, `SCRIBE_KEYRING`, and `SCRIBE_GITHUB_API_URL` from the host environment, and append the words of `SCRIBE_E2E_DOCKER_ARGS` to `docker run`.

### Scripts declare their own rig

A test script names the rig it needs in header comments, so its named recipe, the generic recipe, an aggregate, and a runner outside Docker all select the same one.

Both entrypoints read the headers of the script they are about to run, before anything else consults the environment: `# e2e-timeout: <seconds>`, `# e2e-env: NAME=VALUE` (repeatable), and `# e2e-config: <file>`, which becomes `SCRIBE_EXTRA_CONFIG` from a file beside the script. A value the caller passed wins, so `TEST_TIMEOUT=600 just e2e-visual-find` and the HiDPI recipes' `-e GPUI_X11_SCALE_FACTOR=2 -e RESOLUTION=3840x2160` still vary one knob; a variable that merely holds a default the image bakes in (`SCRIBE_DISABLE_ANIMATIONS=1`) does not count as passed. The block that does this is duplicated verbatim in `docker/entrypoint-func.sh` and `docker/entrypoint-visual.sh`.

The named `e2e-visual-*` and `e2e-func-*` recipes are therefore one-line wrappers over the generic recipes, kept for their names and explanations. A recipe carries arguments of its own only for what cannot be applied inside the container, through `SCRIBE_E2E_DOCKER_ARGS`: `--cap-add NET_ADMIN` for `settings-trust.sh`, `remote-window-clipboard.sh` and `remote-window-close.sh`, a read-only mock mount for the two Beads visual scripts, or an overriding `-e`. Such a script also names those arguments in a `# e2e-docker:` header, and `tools/e2e-docker-args.sh` makes the generic recipes refuse to run it without them rather than run it with the wrong rig. `e2e-func-beads-board` keeps its own `docker run` because it uses a derived image whose entrypoint seeds a board first. `# e2e-optional: NAME` marks a variable a script reads but can run without.

`just e2e-rig-check` (`tools/check-e2e-rig.py`, part of `just ready` and a pre-commit hook) starts no container. It fails on a malformed, repeated or misplaced header or a missing config file; on a script that mentions a rig variable, the wire record, the notification recorder or the settings window without declaring the rig that provides it; on a recipe that passes a different value than the header, on a script's own recipe passing anything its header does not declare, or omitting declared docker arguments; on an `e2e-all-visual` mapping that names a missing recipe, a recipe that runs another script (including a default when the aggregate passes no argument), or does not cover exactly the executable visual scripts; and when the two entrypoint blocks differ. `--list` and `--json` print each script with its recipe and rig.

The visual entrypoint also removes a wire record left by an earlier run and truncates it when it starts the tap, so a script never reads another run's frames from the persistent `test-output/`.

Each E2E image carries a label hashing its Rust, Cargo, Docker, and packaged-script inputs. Generic and specialized recipes validate that label before running, so a changed binary input fails with a rebuild instruction rather than testing a stale image. `tests/e2e` is bind-mounted and deliberately excluded from the hash: shell-only edits keep the no-rebuild fast path. The aggregates, `e2e-visual-agent-action`, and the Beads image builder reuse matching release images and build missing or stale ones. The Beads recipe still builds its derived image with official `bd`. Explicit `docker-func` and `docker-visual` recipes always request a build.

`just deb-dev` ends with `tests/install/dev-package-smoke.sh --package-only`,
which extracts the built `scribe-dev` package and byte-compares every renamed
binary and dev asset plus maintainer script against its source. Protocol unit
tests own MessagePack fields; scanning binary strings added no package proof.
After an operator installs that package, `just package-smoke-dev` repeats those
checks against `/usr`, so a stale client/server or source-versus-installed
A2/A3 visual binary mismatch fails before launch. The Docker A2/A3 contracts
remain the running-client behavior evidence.

`just test-install` separately proves postinst searches the target user's
`PATH` and standard install locations without executing `bd`, and that an
absent executable is a nonfatal hidden-board warning.

### Hardened Runtime Profile

The hardened Docker runtime profile checks both E2E images under network, filesystem, and capability restrictions without changing their release or debug binary profile.

`just e2e-func-hardened <script> image=<tag>` and `just e2e-visual-hardened <script> image=<tag>` reuse the selected image with `--network none`, a read-only root filesystem, and every Linux capability dropped. Hardened containers run as the invoking host's numeric UID/GID, so a fresh host-owned `test-output/` remains writable without `DAC_OVERRIDE`. `/run`, `/tmp`, and `/root` are isolated tmpfs mounts owned by that identity; fixed `USER`, `HOME`, and `SHELL` values give the passwd-less numeric user a complete PTY environment. `/tests` stays read-only and `/output` remains the only writable bind mount.

Run the profile's real smoke checks with:

```bash
just e2e-func-hardened func/smoke.sh
just e2e-visual-hardened visual/titlebar.sh
```

The optional `image=<tag>` argument composes with both release and debug image tags. Normal `e2e-func` and `e2e-visual` runs retain the default Docker runtime profile.

Visual recipes omit GPU passthrough by default because lavapipe supplies deterministic software Vulkan. Set `SCRIBE_E2E_GPUS=all` (or another Docker GPU request) to opt in; hosts without NVIDIA container tooling need no special flag.

Every recipe runs `--network none` and mounts `./tests/e2e` at `/tests:ro`, leaving `/output` as the only writable bind mount. `e2e-visual-settings-trust`, `e2e-visual-remote-window-clipboard` and `e2e-visual-remote-window-close` add `NET_ADMIN` to build a synthetic LAN inside the container for the production network-fingerprint gate. That capability is namespaced and both veth ends stay in the container, so the host's routing and iptables state is still never touched. Both entrypoints export `SCRIBE_E2E_SANDBOX=1`, and every func or visual shell script checks that sentinel before its first command and exits 99 when invoked directly on the host.

Every recipe mounts `/output` through the shared `e2e_output` justfile variable, which also passes the invoking `HOST_UID` and `HOST_GID`. Both entrypoints `chown -R` `/output` back to that identity from their exit trap. The default runtime profile runs the container as root, so without the handback the bind-mounted `test-output/` returns root-owned: `git worktree remove` then fails on an agent worktree and the directory survives the branch, needing a privileged `rm`. Hardened containers already run as that identity, so the chown is a no-op there.

`just e2e` runs every executable `tests/e2e/func/*.sh` script in sorted order. It discovers scripts directly, with special dispatch only for tests needing a different image or a host-side step first; environment and timeout come from each script's header. Only `env-persistence.sh` declares `SCRIBE_KEYRING=1`; the three AI shell scripts mark it `# e2e-optional:`, so their more expensive encrypted rows remain the focused opt-in commands documented below.

`just e2e-all-visual` runs every executable `tests/e2e/visual/*.sh` test serially except the manual `drag-latency-probe.sh`. `update-common.sh` is a non-executable sourced helper, not a test. Each test delegates to its named recipe when one exists, which adds only the docker-level arguments a script's header declares; remaining tests use `e2e-visual`. A sorted inventory-to-mapping comparison makes omissions fatal.

The visual aggregate truncates `test-output/e2e-visual-summary.jsonl` at startup, then immediately appends one JSON object after each script. Rows contain `script`, `recipe`, `status` (`pass` or `fail`), integer `exit_code`, and integer `duration_s`. Failures do not stop later scripts, but any failure makes the aggregate exit nonzero after collection.

E2E aggregate runs are serial-only on one host. Concurrent runs would race on shared `test-output/`, overwrite the single release/debug Docker image tags, and collide in the shared `/run/user/<uid>` Scribe socket namespace. Use separate hosts rather than parallel local invocations.

No aggregate silently retries a failure. A repeatedly flaky script needs a quarantine bead recording evidence and an owner before any temporary exclusion; the inventory check must represent that quarantine explicitly so omission cannot masquerade as coverage. Current functional and visual inventories have no quarantined scripts.

## E2E CI

GitHub Actions runs a blocking pull-request smoke gate and an informational nightly suite on GPU-less Ubuntu 22.04 runners.

`.github/workflows/e2e.yml` runs the smoke job for every `pull_request`. A manual `workflow_dispatch` choice can also select `smoke` or `nightly`; the daily schedule and manual `nightly` choice are the only triggers for the nightly job, so no trigger can start both jobs.

The blocking smoke job has a 70-minute timeout and a warm-runtime target of at most 25 minutes. It builds release binaries and both Docker images, then runs `func/smoke.sh`, `func/session-exit-status.sh`, `func/cli-smoke.sh`, `e2e-func-workspace-transfer`, `visual/titlebar.sh`, `e2e-visual-workspace-drag-tearout`, `e2e-visual-workspace-drag-palette`, `e2e-visual-workspace-cross-window`, `e2e-visual-tab-drag-cross-region`, `e2e-func-beads-board`, and `e2e-visual-beads-board` through Docker-only just recipes. The two board contracts are the real-`bd` interaction/lifetime matrix and running-client A2/A3 visual inventory; neither reuses a static mock capture. Two local runs on 2026-08-02 passed in 119.86 seconds cold and 18.47 seconds warm.

The informational nightly job has a four-hour timeout and runs the complete `just e2e` and `just e2e-all-visual` aggregates described above. Each aggregate runs even if the other fails, and the job reports a failing outcome without failing the workflow. It never retries; repeated flakes follow the quarantine-bead contract above.

Smoke and nightly use the same `e2e-release` Rust dependency cache key under the `v1-rust` prefix. Scheduled runs save dependencies even if a later test fails, so the next run can reuse them. Docker Buildx imports and exports GitHub Actions layers under separate `e2e-func` and `e2e-visual` scopes, loading the results as the exact `scribe-test-func` and `scribe-test-visual` tags consumed by the just recipes.

Both jobs share the same build steps. `tools/e2e-stage.sh` runs `just build-release` once and stages the five binaries together. Each Dockerfile copies only the binaries it needs and installs the CLI as `scribe`. The functional step builds the `func-runtime` target, because the last stage of `docker/Dockerfile.func` starts from `scribe-test-visual`, which the job builds afterwards. Both steps stamp the `scribe.e2e.inputs` label with the hash from `just --evaluate e2e_image_inputs_hash`, which `e2e-image-current` checks before any script runs. The Buildx builder is created but not selected and each image step names it, so the plain `docker build` calls inside the recipes stay on the default builder. A container-driver builder cannot start a stage from an image in the local store and leaves its own results out of it.

A new PR revision cancels the previous smoke, Quality and Mobile runs for that PR only. Smoke failures retain `test-output/` for seven days when present.

Failed nightly runs upload `test-output/` for 14 days, including `test-output/e2e-visual-summary.jsonl` when the visual aggregate starts. Manual nightly runs upload the same directory even on success and always write suite outcomes to the GitHub Actions step summary for acceptance evidence.

Hosted validation covers the smoke job. Pull-request run 47942970747 on 2026-12-07 passed every step: both image builds, the four functional scripts, the five visual smoke scripts, `e2e-func-beads-board`, whose `docker-beads-read-e2e` dependency also proved the default-builder arrangement, and `e2e-visual-beads-board`. The job took 39 minutes against the 25-minute warm target: about 5 installing packages, 11 compiling release binaries, 15 in `e2e-func-beads-board`, and 3 each in the visual smoke scripts and `e2e-visual-beads-board`. The next run, 47949509715, restored the Rust cache that run saved and took 31 minutes: 6 compiling, 15 in `e2e-func-beads-board`, so the warm target is not met while that contract is in the job. A manual-nightly artifact/summary result still has no hosted run to cite.

`quality.yml` runs `just clippy` and `just test` on `ubuntu-22.04` and `macos-15` through one matrix. A failure on either platform leaves the other running. Both use the same recipes as `just ready`. Quality sets `CARGO_PROFILE_TEST_DEBUG=0` to reduce compilation time and cache size. Test assertions and overflow checks stay enabled; local builds keep their debug symbols.

The lint-suppression job also runs `tools/check-e2e-rig.py`. After Linux Clippy populates Cargo's git checkout, `tools/check-gpui-fork.sh --require-upstream` compares the vendored tree against the pinned revision plus its patch.

Quality also sets `SCRIBE_CARGO_LOCKED=1`, which makes those two recipes pass `--locked`: a manifest change that leaves `Cargo.lock` stale fails the run instead of being re-resolved. The variable is unset locally, where cargo may update the lockfile. A separate `format` job runs `cargo fmt --all -- --check`, the non-mutating form of the `cargo fmt` in `just ready`, and the lint-suppression job finishes with `tools/check-no-new-lint-suppressions-tests.sh`, the guard's own regression test. A `hygiene` job runs `cargo deny --locked check bans licenses sources`, `cargo machete` and a gitleaks scan of the checked-out ref's history (`--log-opts=HEAD`), each tool installed by `dist/ci/install-tool.sh`. RustSec advisories are left out of that job on purpose: `advisories.yml` runs `cargo deny --locked check advisories` every Monday and on manual dispatch, so an advisory published overnight reports against main instead of failing a pull request that changed no dependency. taplo still runs only in pre-commit, and nothing checks the review dates written beside the `deny.toml` ignores.

Two `ubuntu-24.04` jobs cover the shipped scripts. `install-scripts` runs `just test-install`; it stays out of `just ready` because the harness reads `/proc` and calls `sha256sum`, so it fails on macOS. `shell-integration` installs fish and runs the `shell_integration` unit tests with `SCRIBE_REQUIRE_SHELLS=fish`. Those tests skip when their interpreter is missing, which is how they pass in the matrix job; a shell named in that comma- or space-separated variable must run or the test fails. The job is not on `ubuntu-22.04` because its fish 3.3 rejects the top-level `return` in `scribe.fish`; `ubuntu-24.04` has fish 3.7. Nushell is not installed, so its test still skips in CI.

The macOS job exists because a Linux runner cannot compile `#[cfg(target_os = "macos")]` code at all. Until it was added, the only thing that ever type-checked that code was `release.yml`'s macOS build leg, which fires on a version tag — too late to stop drift, and it runs no tests. That gap is why a `hdiutil` mount-point parse that could never succeed shipped, alongside denied lints in `macos_proc`, `x11_focus`, and `config`. The job needs no system dependencies: the apt list is Linux-only in both workflows.

It runs lint and unit tests only and never invokes the Scribe runtime, so it is distinct from the sanctioned native-macOS runtime validation in [[terminal-images#Terminal Images#Native macOS Metal Validation]]. The residue still outside automated coverage is the install path's restart tail — `SMAppService` registration, client relaunch, and the handoff wait — which no CI job may execute.

## AI-Launch Harness Plumbing

The functional harness can launch structured AI sessions and inspect the provider process without requiring a GPUI client.

`scribe-test session create --ai-provider <claude|codex|pi>` populates production launch metadata; `--ai-resume-mode <new|resume>` defaults to `new`, and `--ai-conversation-id <id>` supplies the resume target (for Pi, a session file). The daemon advertises no Pi capability by default, preserving the old-client fixture and selecting `ShellTool::Pi`, which drops both; starting it with `SCRIBE_TEST_PI_PROVIDER=1` sends the structured Pi launch as given. `--cwd <path>` names the PTY working directory, while `--env-envelope-id <id>` overrides the harness-minted launch id. Omitting every new flag preserves plain-session behavior.

`tests/e2e/bin/claude` and `tests/e2e/bin/pi` are deterministic provider stand-ins on the functional container's `/tests/bin` PATH. Each writes argv one argument per line, an `--ENV--` delimiter, then locale-sorted environment entries outside the read-only `/tests` mount. Pi remains alive until signalled so the harness can prove provider exit closes the tab.

`tests/e2e/func/ai-launch-smoke.sh` requests a resumed Claude launch, then creates Pi once through legacy metadata, once through negotiated structured metadata, and once as a resume of a session file whose name holds a space and a quote. It asserts exact argv, project-root `PWD`, hook discovery and session identity, capability-dependent chrome delivery, envelope preservation, and tab exit.

## E2E Functional Tests

Functional end-to-end tests that drive real sessions through the `scribe-test` harness and assert rendered output.

### E2E Image Build Profiles

Docker harness images build from an explicit release or debug binary profile so diagnostics never overwrite the normal release image tags.

`just docker-func` and `just docker-visual` stage release binaries by default
and retain the `scribe-test-func` and `scribe-test-visual` tags. Run
`just docker-func profile=debug` or `just docker-visual profile=debug` to
stage `target/debug` binaries under the separate `scribe-test-func-debug` or
`scribe-test-visual-debug` tags. No other profile is accepted.

The staging helper lets Cargo rebuild only stale binaries before staging. Each
Docker build labels the image with a hash of its binary and Docker inputs; E2E
recipes reject a missing, unlabeled, or mismatched image with a rebuild
instruction. `tests/e2e` remains outside that hash because it is mounted at
runtime, so shell-only edits do not rebuild an otherwise current image.

### Debug Image Smoke and Diagnosis

Debug-image validation uses named functional and visual smokes with expanded budgets for unoptimized binaries and lavapipe startup.

Build the debug artifacts and both isolated image tags through the supported
recipes:

```bash
just build
just docker-func profile=debug
just docker-visual profile=debug
```

Run the functional smoke with a 90-second budget and the visual titlebar smoke
with a 240-second budget:

```bash
TEST_TIMEOUT=90 just e2e-func func/smoke.sh image=scribe-test-func-debug
TEST_TIMEOUT=240 just e2e-visual visual/titlebar.sh image=scribe-test-visual-debug
```

For single-script diagnosis, reuse the debug image and enable trace logging.
This exact functional rerun is verified:

```bash
TEST_TIMEOUT=90 RUST_LOG=trace just e2e-func func/smoke.sh image=scribe-test-func-debug
```

The `docker/Dockerfile.func` image bundles the workspace's `dist/shell-integration` tree at `/usr/local/share/scribe/shell-integration` so the in-container `scribe-server`'s  resolves them and injects `SCRIBE_SHELL_INTEGRATION=1` plus the per-shell rcfile/ZDOTDIR/XDG plumbing into every spawned PTY. Without this copy, the `shell-integration.sh` e2e test never sees the env var or the OSC marks the integration scripts emit.

### CLI Smoke E2E

`tests/e2e/func/cli-smoke.sh` validates the headless `scribe` CLI against the disposable functional server.

Covered surface is `windows`, explicit-window `action new-tab`, `profile active`, `profile list`, and a server-absent `windows` failure. Window enumeration must return only the connected daemon window, proving the transient CLI request creates no extra window. Action dispatch must arrive at that daemon as `RunAction(NewTab)`. Profile reads must identify the active profile without changing the profile store, and server absence must return nonzero with useful socket error text.

Bare interactive passthrough is intentionally not exercised. Profile-writing commands (`save`, `switch`, `import`, and `export`) and the GUI effect of routed actions are also outside this smoke test; the action oracle covers routing only.

### Real Beads Board Refresh

The functional image uses the official Beads release to prove rooted workspace reads and writes against the server's real `bd` process contract.

`just e2e-func-beads-board` derives a visual image with official `bd`, seeds
an isolated git and Beads repository, and starts the disposable server and GPUI
client with its parent as a workspace root. The client wire must receive a
ready board that classifies the seeded records into their expected lanes.

The board omits the seeded epic as a standalone card while its child keeps the epic title as metadata, and queue totals count only non-epic issues.

The fixture also creates an older P0 Ready card, waits one second, then creates
a newer P4 Ready card. The authoritative snapshot must place the newer card
first, proving lane order follows creation time rather than priority. Those two
ordering-only records are then deleted so later detail and drag phases keep
their focused fixture. The detail click still resolves its card's current lane
and index from the snapshot instead of assuming priority order keeps it first.

The same repository has deterministic epic, blocker, dependent, closed, and
deferred issues. Its detailed issue carries every editable text field and two
ordered comments. Real `bd show --json --include-comments
--include-dependents` replies must expose the parent id and title through the
`parent-child` relation and preserve those fields, relation ids, comment bodies
and authors, close reason, and defer date. The parser accepts real records that
carry both `owner` and `created_by`, preferring the owner rather than treating
the pair as a duplicate field.

The functional run hovers the real workspace badge, then presses and releases
on the blocked card without pointer travel, keeping the gesture inside the
future two-pixel drag threshold. It requires the exact detail request and
matching server response on the client wire, compares every painted field,
relation, reversed comment, and queue classifier with the direct `bd show`,
requires a substantial panel repaint, and copies the painted full ID. Evidence
is written to `beads-real-detail-evidence.json`, `beads-real-bd-show.json`,
and the board/detail screenshots. The wire shape is pinned separately by
[[protocol#Client Messages#Beads issue detail#Named MessagePack round trip]],
while server unit coverage calls
[[crates/scribe-server/src/beads_board.rs#load_issue_detail]] twice and checks
the exact uncached argv.
Together they cover executable discovery, project-root working directory,
command flags, JSON envelopes, queue classification, detail shapes, and
rendering without touching the host's Beads database.

#### Flow epic fixture

[`beads-flow-epic.sh`](../tests/e2e/fixtures/beads-flow-epic.sh) seeds an
isolated real-`bd` five-rank Flow epic with fan-out, fan-in, a satisfied blocker,
and two admission refusals for visual and functional contracts.

The closed foundation fans out to three peers, which fan in before two further
ranks. It keeps satisfied `blocks` edges visible in the full list envelope while
`bd blocked` omits them. A second epic carries a member with no `blocks` edges
and a member blocked from outside the epic, covering both tracker-representable
admission refusals. Beads rejects cycles at write time, including
`--no-cycle-check`, so cycle admission stays a unit-only graph case.

The fixture's own check pins only the `bd blocked` asymmetry, which is a claim
about the tracker rather than about the fixture. Its shape is written from
literals and asserted against the real server by
[[test#Test Harness#E2E Functional Tests#Real Beads Board Refresh#Flow epic admission]];
re-deriving it beside the literals proved nothing the seeding did not already
state.

#### Flow epic admission

The Flow graph is a server decision over the board's own cached `bd` read, so
the functional run asserts it through `scribe-test` rather than through pixels.

`scribe-test beads-epic-graph <epic>` prints the typed
[[protocol#Client Messages#Beads epic graph]] outcome, mirroring `beads-board`
so a script can assert server-owned admission without a GPUI client. The run
seeds [the Flow fixture](../tests/e2e/fixtures/beads-flow-epic.sh) under the
configured root as its own tracker and creates its workspace on the daemon's
window, which adds no region to the painted client and leaves the later pointer
phases their single-region geometry.

Asking the board workspace for the Flow epic must answer `no_epic`: the server
resolves a graph from the requesting workspace's own root, so an id seeded in a
neighbouring region must not resolve. The admitted graph must carry seven
members, eight edges, one closed member, and the `flow-foundation` to
`flow-api` edge whose blocker is closed — the edge `bd blocked` cannot report
and the reason the graph reads the full list instead. Both inadmissible shapes
return `no_graph` with a reason, and a non-epic id returns `no_epic`.

#### Flow view entry and retarget

The painted run proves the clarified interaction: one click opens the panel and
swaps only the strip, and a node moves the panel without moving the epic.

A five-rank admissible epic is seeded into the painted workspace only after
every lane, detail, and drag assertion has finished, so those keep the board
they were written against. Five ranks is what makes the graph wider than the
strip, so its wheel travel, clamps, and position bar are real rather than
degenerate. Its deepest members are blocked, and Blocked is a collapsed tab
with no rows to click, so the entry card is a member the board actually paints.

Waiting for those cards is not a poll. The seed goes through the `bd` CLI, so
the server never observes it and its board cache only re-reads on
`CACHE_TTL` expiry; and the client only requests a board when the pointer
actually moves, because badge hover is edge-triggered, so re-issuing a move to
the coordinates the pointer already holds produces no event and no request.
Parking on the badge therefore waits forever. The run moves the pointer away
and back each round and keeps going long enough to outlast the cache.

Clicking that card must produce both a
`RequestBeadsIssueDetail` and a `RequestBeadsEpicGraph` on the client wire, an
admitted graph from the server, and a repainted strip. Its panel bounds must
start below the strip. The run then clicks the clear rank-0 node, proving the
real pointer reaches the handler despite the open panel, before Tab plus Enter
activates its next node. Both requests must target different members while the
epic-graph request count stays put, since the graph is frozen at open.

Hover on a node must change the graph band and leaving must restore it in
full: that is the trace, and its geometry comes from the contract's node box,
rank pitch, and graph band rather than from a screenshot-specific offset.

The wheel is asserted through the painted position bar. A wheel that travels
moves the bar's own mark, moves the graph with it, and reaches neither the pane
nor the mark past either end: further wheels at an end leave the mark exactly
where it was, and wheeling back lands on the origin again. Both the travelling
and the clamped clicks are bracketed by the SGR mouse-frame count, because a
surface that handles a gesture owns it even when its own response is a no-op.

Both exit controls are real: `← LANES` at the band's own left padding, and the
mode pair's `LANES`, located from the selected `FLOW` chip's painted left edge
rather than a guessed text width. Each must return a measurable A2 seam row.
Reopening after an exit must request the graph again, since exit drops it.
Leaving Flow must return usable lanes: a currently painted card with no epic
opens its panel and asks for no graph.

#### Lane wheel scrolling and pointer isolation

A2-I7 through the shipped client: the lanes claim every wheel over them, move
only the lane the pointer is on, and clamp at both of its ends while the pane
behind the strip receives nothing.

The target lane is resolved from the live board rather than named: A2 paints
three whole rows at the default strip, so the run takes whichever of Backlog,
Ready, and In progress the snapshot currently overfills -- which lane that is
depends on every drag and keyboard move the phases above landed. Its comparison
uses the measured track's own row box except its central relative-age column:
that clock-driven label can tick during the run, while the title, status, row
edges, and positions on both sides still make a shifted row differ. Captures
move the pointer out of the lane so a row tooltip cannot enter that oracle.

Three notches down must move that box; twelve more must reach the last row and
four past it must change nothing; twenty back must land on the baseline again.
Every one of those clicks is bracketed by `wheel_report_count`, the SGR wheel
frames the pane's still-live 1003/1006 reporting would emit -- travel and both
clamps alike, because a surface that handles a gesture owns it even when its
own response is a no-op. Ending at the first row is also how the phase hands
the board back to the row geometry every later phase reads.

#### Painted A2 geometry

The functional run resolves every board coordinate from the generated machine
contract plus the pixels the client painted, never from lane arithmetic.

`just e2e-func-beads-board` mounts `.impeccable/mocks/a2a3-contract.json` at
`/mocks`, and the script reads its `geometry.a2` and `geometry.a3` blocks for
the constants the mock fixes: the 44px left control gutter, 10px right padding,
16px track gaps, 36px tab width, 24px headband, 51px row, three-row body, the
drawer's own bounds, the text steppers, and A3's band, graph, node, rank-pitch,
and position-bar numbers. Copying those numbers into the script instead would
let the mock and the suite drift apart silently.

Where the adaptive rail actually put its tracks is measured, not derived, and
so is the pill's Beads mark every hover aims at (`badge-center`).
The shared [`beads_board_image_oracle.py`](../tests/e2e/beads_board_image_oracle.py)
`rail-search` finds the one row where every visible track -- full lane, pinned
lane, and collapsed tab alike -- paints its 2px state seam at
`lanes_padding_top + head_h`, which yields both the strip's own top (the OS
titlebar is the only offset no contract owns) and each track's left edge and
width. A valid row's first track starts at `lanes_padding_left`, so rows
without ink there skip the full scan. Card and target coordinates come from
that measurement plus the contract's row pitch, so a lane that collapsed to its legible header width, a
pinned 0.85 share, and a 36px tab are all addressable by the same two helpers.
Every gesture re-measures, because a card that changed lanes reflows the rail
behind it. A pinned board is its region's top card, inset `PANE_CARD_MARGIN`
(6px) from the region's sides, so each measurement reads the region's
persisted pin and, when it is set, searches through
`BEADS_PINNED_BOARD_INSET` over the narrowed width and shifts the reported
track positions back into region coordinates; the text-scale clicks add the
same inset. The visual suite's `board-top` reuses the same seam search through
`find_strip`, so both suites locate the strip one way. The same `widest-run`
probe locates the drawer's top border, A3's position-bar thumb, and the
selected `FLOW` chip; `contract-env` exports the same generated contract
fields to both suites.

The measurement is also an assertion: the run requires exactly five tracks, the
first at the contract's gutter, and both collapsible queues at 36px before it
touches anything.

#### Card drag writes and pointer isolation

The network-none real-bd GPUI run proves the production drag contract and terminal-pointer boundary through the shipped client.

[The script](../tests/e2e/func/beads-board.sh) checks native claim status,
actor, and start time,
close and board-side Undo after its Applied result and a later board snapshot,
clicking the Undo button the close toast paints in the section's top-right
corner, defer clearing, classifier-won repaint, and zero writes for rejected,
same-lane, and collapsed-Blocked-tab drops. Every toast is captured, and the
close toast's Undo clicked, straight after the typed result that raised it
and before any `bd show`: under load that read waits on the post-write board
refresh for longer than a toast lives. It keeps the `SingleController`
owner,
proves SGR 1003/1006 reporting is live, then requires zero mouse-frame growth
during each gesture. The readiness probe waits for an actual SGR motion frame
after DECSET crosses the PTY and client, rather than guessing with a sleep. The
close target is the painted collapsed Done tab, which is the only Done target a
default board has. The
behavior belongs to
[[client#Client#Beads Board CLI Data Source#Board interaction and issue detail]].

#### Collapsed rail drawer, pin, and pinned drop

The rail's own controls are proved by pointer and keyboard against the real
board, with the drawer's contract bounds as the oracle.

Hovering a collapsed tab must paint the drawer's top border at
`width - drawer_right - drawer_w`, and the Backlog track measured through that
same frame must be byte-identical to the idle one: the drawer overlays the
lanes rather than joining their row. Crossing from the tab into the drawer
keeps it open, Escape closes it, and a pinned lane is never a drawer -- which
is why finding that border after an unpin also proves the unpin.

Leaving the rail closes it too, on the hover grace's own expiry, and that
phase carries a load the others do not: the pointer park is the last event
the client receives, so the frame that has to erase the drawer is the expiry
timer's and nothing else's. Every other transition here is driven by an input
that requests its own repaint, which is precisely why a strip whose cached
subtree applies new inputs a frame late passed all of them and left the
drawer painted on this one (`scribe-sa1d`; the mechanism and its headless
gate are
[[client#Client#Beads Board CLI Data Source#Cached strip painting]] and
[[test#Test Harness#GPUI Client Headless Suites#Root-synced child invalidation]]).
Re-entering the tab afterwards restores the state Escape's phase expects, and
doubles as the proof that the expiry left the rail hoverable rather than
wedged.

Clicking a tab pins its lane wider than a tab while the other stays 36px, and
pinning the second replaces the first. The click leaves that lane's control
focused, and tab, drawer, and pinned `×` share one handle, so Enter unpins into
a focus-opened drawer and Enter again pins it back: pointer and keyboard reach
the same two states. A card dropped on the pinned Done lane closes through the
same guarded `close_issue` verb the collapsed tab takes, and `bd show` must
report it closed with a native `closed_at`. That read lives here rather than
beside the collapsed-tab close, whose five-second Undo it could outlast. The
pinned head's `×` returns the rail to two tabs.

#### Keyboard card move

A2-I6 runs through the shipped client with no pointer at all once the row has
focus.

A row click deliberately does not focus the row -- the row's own mouse-down
stops propagation ahead of GPUI's focus transfer, and A2-I4 asks a click to
open the detail, not to focus -- so the run reaches the keyboard path the way a
keyboard user does. Clicking a rail tab focuses it, and the tab is painted
immediately after the last In-progress row, so one Shift+Tab lands on that row;
the run first asserts that lane holds exactly one card, so the step has a
single target.

Space grabs it, Right names the collapsed Blocked tab and Enter there writes
nothing, Space and Left name Ready and Enter writes the same `set_status` verb
the pointer drop sends for that target, and a third grab cancelled with Escape
leaves the tracker untouched. No `KeyInput` frame reaches the pane across any
of it.

#### Board text scale

The text steppers are in the strip's left control gutter, at the contract's own
`zoom_left`/`zoom_top` offsets rather than the retired top-right corner.

Two clicks on `+` must repaint the strip and two on `−` must return it to
within a small residual, while the measured strip top does not move: text scale
recomputes the rail and the whole-row count without touching the stored board
height.

#### Flow liveness lifetime

Real hook events drive A3-L3, not an injected paint. The run reads the
`IssueFocused` frame for each binding off the client wire before it compares
halos, and `state_cleared` is the real lifecycle hook that ends a claim.

One `scribe-hook-helper issue_focused` on the primary session must change the
graph band. A second tab is a second real session on the same issue, and
clearing only the first must leave the halo standing; clearing the second
removes it. The phase then exits Flow, closes the tab it opened, and waits for
that session's `SessionExited`, so the next phase starts on the one-session
board this one was handed.

#### Board resize and text scale lifetime

A2-R1, A2-R2, and A2-R3 through real controls, with the window geometry record
as the oracle for what the board persisted and the painted rail as the oracle
for what it allocated.

A2-R2's limit applies to an active lane that holds work, so a
lane holding nothing is never starved and collapse can never be reached on a
board whose Backlog and In-progress are empty -- which is what the phases above
leave behind. This phase therefore seeds one real `bd` card into each and
asserts all three active lanes hold work before it measures anything; a
width-only assertion over that empty board would be about the fixture, not the
contract.

It then pins Blocked at full width, drags the real floor bar down by exactly
one row, and steps text to the 1.6 ceiling: the strip top must not move and the
stored height must not change, which is A2-R3's own claim. Narrowing to the
derived `MIN_BOARD_W` floor starves the three active lanes at that scale, so
the pin auto-collapses to a 36px tab while the record still names it, and the
rail still ends inside the board's right padding because A2 answers a narrow
region by reallocating rather than scrolling. Widening restores the lane with
no second click. Teardown returns 1.0 text, the designed height, no lane pin,
no board pin, and the window size the phase was handed.

#### Two-region isolation and cleanup

A3-R1 and A2-BD4 need a second real region, because at x=0 "anchored to its
region" and "anchored to the window" look identical. Each region's rail is
measured from a screenshot cropped to that region before the shared geometry
helper sees it.

A split region is a fresh context that sends no CWD of its own, so its own live
terminal emits OSC 7 to put it on the fixture project before its board is read.
A pointer Flow entry in the second region must leave the first one's persisted
furniture, painted track geometry, and strip pixels untouched, and a real pin
gesture in the first region must not exit the second one's Flow. A real `cd
/tmp` clears the project root, bypassing the board cache. The probe waits for
fresh CWD and `NotDetected` messages for that session and workspace. Its board
pin, board, and Flow all go, while the sibling's tuple and rail are unchanged. A2 has no lane-scroll lifetime because it has no
A2 scroll axis.

#### Restart and restore lifetime

The final phase restores non-default board furniture while Flow expires.

It recreates the right region's real Flow board after isolation deliberately
removes it, then independently writes its board pin, Blocked lane preference,
non-default height, and text scale. It opens Flow, restarts the client, and
requires A2 plus the exact persisted tuple on the restored region while the A3
position bar is absent. Widening that same restored region makes the saved
Blocked preference visibly expand; one more floor drag and text-scale step prove
the fresh client consumed the values rather than merely retaining the file.

The original `persisted lane ... was blocked, not none` failure was a test bug,
not a renderer defect. Its `36px` assertion measured the right region after
`wait_region_rail "$HALF"` while claiming the left stored pin, and it encoded
width-triggered collapse. A2-R2 instead collapses only when the three active
lanes would starve; the draft fixture had empty Backlog and In-progress, so a
504px pinned Blocked lane correctly stayed expanded. The subsequent click then
landed on that expanded lane body rather than a collapsed tab and could not
unpin, leaving `blocked` in the record. The restart phase therefore checks the
persisted preference directly and widens an explicit region to observe its
restoration, never asserting that narrow width alone produces a tab.

The widen moves the window to the screen origin before it resizes. A centred
window is granted only the width left between its own x and the screen edge, so
the request was clipped while the client still split at half the width it asked
for, and the right region's crop ran off the captured window. The phase asserts
the granted width so a clipped widen names itself instead of surfacing as a
region that painted no rail.

#### Official Beads Write Contract

The network-none functional image proves the representative official CLI verbs Scribe invokes.

`just e2e-func-beads-write-contract` verifies official bd 1.1.0 field, label,
comment, claim, close, and reopen behavior. It pins native actor resolution,
claim start state, close facts, and reopen cleanup without depending on private
flags or build metadata. This is the executable proof for
[[server#Server#Beads issue writes#Serialized executor]].

#### Server Beads Issue Writes

The server functional path proves typed serialized mutations persist and push an authoritative board refresh.

[[crates/scribe-test/src/daemon.rs#handle_beads_issue_write]] uses the project root from `WorkspaceInfo` or a matching `WorkspaceNamed`. It refuses to send without a root and waits for a result matching workspace, issue ID and root. Identical issue IDs in two forks must not satisfy each other's requests.

The server IPC regression requires `PreconditionFailed` for a missing or stale root and no reply for a foreign workspace. It delays delivery across a project switch to verify that the original owner receives the outcome. Replacing the owner must suppress it for both connections. See [[protocol#Client Messages#Beads issue writes]].

`just e2e-func-beads-issue-write` sends one representative of every write
family through `scribe-test beads-write`: title, description, acceptance,
notes, design, spec id, priority, type, labels, status, guarded comment, claim,
close, and undo. It re-reads the tracker with `bd show` after each grouped
family and requires `board_pushed: true` plus `result_before_board: true` after
every successful write.

A seeded mutation between guard capture and the Scribe request must return
`PreconditionFailed` without landing its comment. A deterministic `bd` shim
then forces both nonzero exit and the 15-second server timeout; neither may
replace the last-good board or persisted title.

The run writes `beads-write-fields.json`, `beads-write-final-show.json`, and
`beads-write-last-good.json`. These preserve direct `bd show` evidence for
field, lifecycle, conflict, and failure assertions.

##### Root fan-out

A successful refresh reaches every authorized local board on its project root without crossing repository or sharing-mode boundaries.

The focused IPC test uses two local `SingleController` windows with distinct
workspaces on one root and an equally authorized window on another root. Both
matching workspace ids receive the refreshed board; the unrelated root does
not.

#### Real GPUI write persistence

The real-bd GPUI run proves editor isolation, failure notices, and timeout convergence through the shipped client instead of an injected fixture.

`just e2e-func-beads-board` compares loaded detail with direct `bd show`, then
uses the transparent wire tap as the pane-byte oracle. Text typed while the
inline editor owns focus must emit zero `KeyInput` frames and no write. Forced
nonzero and timeout writes must return typed failures, keep the persisted
title, and change at least 500 panel pixels for the failure toast and the
timeout warning toast.
Timeout must request both board and detail again.

Evidence is `beads-real-detail-evidence.json`,
`beads-write-gpui-final-show.json`, `beads-write-last-good.png`,
`beads-write-nonzero-notice.png`, and `beads-write-timeout-notice.png`. The run
uses the default `SingleController` owner because the shared-pane rig correctly
has no Beads detail or write capability.

#### Real pointer editor checkpoint

The live functional proof derives its field coordinates from the painted detail surface and proves pointer activation commits one serialized title write without leaking keys to the terminal.

The image-difference bound crops out the live title and status bands, blanks
the board strip's 197px reservation out of the difference, accepts either the
exact 560px panel surface or its 590px shadow-inclusive width, then normalizes
to the surface before targeting the title. Masking the strip is what keeps the
bound the panel's: since Flow landed a card click swaps the strip into that
card's epic graph as well as opening the panel, so an unmasked difference
spans strip plus panel and bounds both together. It moves the active caret
and bounds the changed title pixels, then selects all
and requires a larger highlight diff before typing. It submits with Enter,
requires exactly one `set_title` wire verb and Applied result, and confirms the
exact `bd show` value. The retained caret and selection crops plus
`beads-editor-pointer-checkpoint.txt` precede independent card-drag assertions,
so a later drag failure cannot obscure this editor result.

#### Beads Write Executor Unit Contract

Docker-only server unit tests pin argv, capability, deadline, cache, and generation behavior without touching the host runtime.

`just docker-unit-beads-write` compiles and runs the Beads-board module tests
and focused client Beads tests inside `docker/Dockerfile.func`. The suite covers
every ordinary server argv, PATH capability, fresh guard rejection, stable
private lock paths and modes, same-root serialization, distinct-root
independence, timeout release, stale-refresh rejection, last-good cache
retention, root-scoped multi-window push, panel intents, and typed IPC lowering.

The recipe invalidates only its `beads-write-unit` stage and keeps Cargo's
registry and Git download caches. The unit stage inherits the package-only
functional base, so it needs no staged release binaries. Its build target is
not shared, so a linked worktree always compiles and runs its own source.

#### GPUI Rebuild Viewport Unit Contract

Docker-only client unit tests keep whole-pane replay validation independent of host Cargo and staged runtime binaries.

`just docker-unit-client-rebuild` builds the `client-rebuild-unit` stage from
the package-only functional base and runs only the five exact viewport-anchor
tests. The stage keeps Cargo's download caches but no build target, so each
linked worktree compiles its own current source.

The load-bearing server tests are
`composes_every_write_verb_for_the_official_cli_without_private_guards`,
`fresh_guards_are_checked_only_after_entering_the_project_lock`,
`project_write_lock_serializes_one_root_without_blocking_another`,
`generation_fence_discards_refreshes_started_before_a_write`,
`write_timeout_kills_the_whole_bd_process_group`, and
`beads_board_refresh_reaches_each_authorized_same_root_workspace`. Their
adjacent `@lat` comments link them to this executor section and
[[test#Test Harness#E2E Functional Tests#Real Beads Board Refresh#Server Beads Issue Writes#Root fan-out]].

### AI Shell Environment Matrix

Three functional scripts verify structured AI launch behavior across the supported bash, zsh, and fish shells without relying on a GPUI client.

Every script exports `SHELL` before restarting the disposable container server, because the session shell is resolved env-first from the daemon's own environment. The deterministic Claude stubs record resumed-provider argv and the environment after shell startup; the Bash row also covers a Codex stub.

What all three now assert is that an AI tab starts the shell exactly as a plain tab does. Each script places its provider stub's `PATH` in the file a plain tab reads and nowhere else, so a regression that reintroduces a bespoke AI launch produces a command-not-found provider and records no invocation at all.

The matrix covers the server side of AI-tab working directories: an existing `--cwd` is preserved, while a nonexistent path falls back to `$HOME`. Choosing that directory is a client concern — the project root of the focused region, then the focused pane's CWD — and needs no server-side row.

Each script keeps its startup, integration, cleanup, argv, and cwd assertions active without a keyring. With `SCRIBE_KEYRING=1`, the functional entrypoint's integrated Secret Service fixture enables a real plain-shell env delta to pass through the production 100 ms debounce into an encrypted `.envz`; an AI launch using `--env-envelope-id` must expose that delta in the deterministic Claude stub and consume its session-specific file from `$XDG_RUNTIME_DIR/scribe/env-apply/`.

Run the covered keyring rows exactly as:

```bash
SCRIBE_KEYRING=1 just e2e-func func/ai-shell-env-bash.sh
SCRIBE_KEYRING=1 just e2e-func func/ai-shell-env-zsh.sh
SCRIBE_KEYRING=1 just e2e-func func/ai-shell-env-fish.sh
```

The source session stays alive while polling for the `.envz` and through AI consumption because persistence has no shutdown flush. With the flag unset, every script skips only the encrypted row and retains all non-keyring assertions.

#### Bash AI Shell Environment

`tests/e2e/func/ai-shell-env-bash.sh` verifies that bash starts non-login for an AI tab and reads `.bashrc`, the same file every other Scribe tab reads.

The fixture defines `claude()` and `codex()` wrappers that export distinct markers before forwarding every argument to deterministic stubs. Requested-CWD and home-fallback resumed launches must record the matching marker and exact provider argv (`--resume` for Claude, `resume` for Codex), proving shell command resolution without using either real CLI. The requested-CWD sessions must finalize with each stub's zero status, proving the status exit closes the tab. Both stubs must also see `.bashrc`'s startup marker and PATH and none of `.bash_profile`, `.bash_login`, or `.profile` — the three login-profile files a non-login bash never touches. They require `SCRIBE_SHELL_INTEGRATION=1` while the restore-file and `ENV` variables are absent.

#### Zsh AI Shell Environment

`tests/e2e/func/ai-shell-env-zsh.sh` verifies `.zshenv` → `.zshrc` ordering through the redirected integration bootstrap, with `.zprofile` unread because the shell is not a login shell.

The integration marker is probed from `.zshrc` rather than `.zshenv`: Scribe's `ZDOTDIR` bootstrap sources the user's `.zshenv` before the integration script, so only files after it can observe the attachment. The stub must see that order and marker, with `ZDOTDIR`, `SCRIBE_ORIG_ZDOTDIR`, and the restore-file variable removed before exec — the last proving the appended `-c` command consumed the delta that zsh's prompt-deferred apply never reaches.

#### Fish AI Shell Environment

`tests/e2e/func/ai-shell-env-fish.sh` verifies Scribe's vendor `conf.d` script runs before the user's `config.fish` and supplies the provider PATH.

The stub must see the vendor/config order and integration marker, with `SCRIBE_ORIG_XDG_DATA_DIRS` and the restore-file variable removed before exec. `XDG_DATA_DIRS` is asserted to exclude Scribe's `shell-integration` entry rather than to be absent: a plain fish tab hands the variable back as the XDG default when the server's own environment carries none, and matching plain-tab behavior is the point.

### AI Indicator E2E

Three scripts cover the AI state indicator, context-window percentage, and Codex root/subagent hook isolation through the structured hook channel.

Transport and readback are the two things these scripts get right that a naive version cannot. AI state, prompt text, and context % travel over the hook channel — OSC 1337 parsing for them was removed by spec 003 FR-022 — so the scripts run `scribe-hook-helper` inside the session shell, where the server exports `SCRIBE_HOOK_SOCK` and `SCRIBE_SESSION_ID`. Readback cannot use a screen snapshot:  returns the server's PTY grid, and the prompt bar and tab label are client chrome that never appears in it. `scribe-test ai-chrome` renders the session's live AI state through  instead, emitting prompt-bar and tab lines whenever a percentage exists, except while an attention pulse suppresses the tab suffix.

Both scripts park the shell in `read` after firing hook events. A returning shell prompt (OSC 133;A) tells the server the AI tool exited, and  then synthesizes an `AiStateCleared` that would wipe the state the helper just set. Parking the shell reproduces production, where hooks fire while the AI tool owns the foreground; releasing the parked shell is how each phase resets to a clean slate.

#### AI Context Thresholds E2E

Seven-phase test in `tests/e2e/func/ai-context-thresholds.sh` validating prompt-bar and tab inline % across all threshold bands for Claude and Codex.

Claude phases set `processing` plus a prompt and a context refresh of 50/72/91. Every phase requires the value on two chrome surfaces (prompt bar + tab inline), including the 50% Ok band. Codex repeats the same provider-symmetric checks at 51/73/92.

#### AI State Indicator E2E

Nine-phase test in `tests/e2e/func/ai-state-indicator.sh` covering the state machine end of the same channel.

It cycles all five `AiState` variants without corrupting the grid, asserts a context refresh of 42 reaches the AI chrome, and verifies a shell prompt clears retained prompt/provider chrome after a keystroke dismisses the visible attention state. It also confirms a legacy OSC 1337 payload stays invisible, drives rapid transitions without deadlock, checks explicit clear, and closes a session with live AI state. Its final phase restarts only the disposable Docker server with `terminal.ai_session.shell_integration.enabled = false`, keeps the provider foregrounded through SessionEnd, and proves explicit `state_cleared` removes the hook chrome without an OSC 133 fallback.

#### Codex Subagent Hook Isolation E2E

`tests/e2e/func/codex-subagent-hooks.sh` proves child hook payloads cannot replace foreground root AI state.

The fixture sends a root `PostToolUse` backed by a 43% transcript, then a child `PostToolUse` backed by a 93% transcript under the same ambient session. It requires only the root processing/context events, then repeats the isolation check for root and child `PreToolUse`.

### Env Persistence Create-Path E2E

`tests/e2e/func/env-persistence.sh` verifies launch ids on every run and, with the opt-in keyring fixture, encrypted env-delta persistence and restore.

It reads the entrypoint session's id back with `scribe-test session envelope-id`, creates a second session and asserts its id is a distinct UUID (a shared constant would satisfy a bare non-empty check), and drives the second session to a prompt so the id provably belongs to a live launch rather than a bookkeeping entry.

With `SCRIBE_KEYRING=1`, the functional entrypoint starts a session D-Bus and unlocked Secret Service before the server. The script enables persistence, exports a unique value from a fresh integrated shell, and polls the launch's real `.envz` past the 100 ms production debounce. It requires private file permissions, rejects plaintext leakage, then creates another session with the same envelope id and observes the restored value, proving the encrypted write/read path end to end.

Without `SCRIBE_KEYRING=1`, only the launch-id and live-session checks run. The remaining persistence caveat is that there is no shutdown flush: tests must keep the source session alive and poll for debounce completion before closing it.

### Plain-Shell Env Restore Ordering

Disposable zsh/fish startup probes verify post-rc restore precedence without attaching to a Scribe process or host socket.

Each probe uses isolated `HOME`/XDG/runtime paths, a staged restore file, an rc/config export that conflicts with it, and a stub hook helper. At the first prompt the restored value must win, the file and transport variable must be gone, and exactly one `--baseline-ready` frame must contain both the restored value and an rc-only export. A second prompt after one session-only export must emit only that export as the delta, proving rc-only values remain baseline state. Companion AI-mode probes require the marker to be consumed while the restore file remains and no plain-tab initializer is installed, preserving post-login preamble ownership.

### Fresh Create Geometry E2E

`tests/e2e/func/fresh-create-geometry.sh` asserts the create-is-an-attach contract: the PTY starts on the grid the create named, the create draws no `SessionReplay`, and no `SIGWINCH` is spent on a grid that did not change.

The oracle for the signal count is a size reporter running inside the pane — a `trap 'winch=$((winch+1))' WINCH` installed once the shell is at its prompt — read back with `echo` alongside `stty size`. It has to be in-pane because a shrink-and-regrow pair is invisible in every screen snapshot: the grid ends exactly where it started. Phase 3 re-attaches at the pane's own geometry and requires the counter to still read zero; phase 4 asserts that attach *did* send a replay, which is what keeps phase 2's `replay status --expect-frames 0` from passing vacuously, then resizes to a different grid and requires exactly one signal.

### Shared-Grid Debounce E2E

`tests/e2e/func/viewport-debounce.sh` checks that a drag in a shared pane costs paced `SIGWINCH`es, not one per report, and ends at the final drag size, while its sibling keeps its dimensions and receives no signal.

It reuses the in-pane `trap 'winch=$((winch+1))' WINCH` oracle for the same reason the geometry script does: a mid-drag apply and its correction leave no trace in any screen snapshot. Phase 1 is what makes the test reach the code at all: `Resize` is only a viewport report in a shared mode, and the mode is snapshotted onto the share at claim time, so the script rewrites the config to `free_for_all` and restarts the disposable server *before* the harness daemon says Hello. Phase 3 reports 16 viewports 50 ms apart, closer together than the 250 ms batch interval. It fails if the drag fits inside one interval. Halfway through, `stty size` must already report a width from the first eight reports. A trailing-only timer would leave it at the original 110 columns. Phase 4 requires at least two signals and allows at most one signal per started interval plus two, the bound [[server#Remote Control#Sharing]] batching gives (the first batch 50 ms after the first report, later ones at least 250 ms apart), and has the pane judge its own count; one apply per report gives sixteen and fails it, and so does a drag slow enough to make the bound reach sixteen. The script once required exactly one signal, from when the server waited for reports to stop; a drag that never paused then never reflowed, and the server now paces instead.

### Resize Coalescing E2E

`tests/e2e/func/resize-coalescing.sh` asserts the paced half of the direct grid-set path: a `SingleController` drag costs at most four applies per second, and it still lands on the size it stopped at.

It is the `SingleController` counterpart to the shared-grid script — the default mode, so it needs no config rewrite — and reuses the same in-pane `trap 'winch=$((winch+1))' WINCH` oracle, since a drag's intermediate grids leave no trace in a snapshot that ends where the last report put it. Phase 2 reports 40 one-column steps 30 ms apart, times the drag, and derives the signal ceiling from the elapsed span rather than a constant, so a container slow enough to space the reports an interval apart fails as "cannot distinguish pacing" instead of passing vacuously. An unpaced server spends one signal per report and fails phase 3 on the verdict the pane computes for itself.

### Session Lifecycle E2E

Scripted lifecycle coverage proving the GPUI client survives detach, hot-reload, and full cold restart against a disposable test server — never the user's live server (the CLAUDE.md invariant), as the harness runs its own `scribe-test server`.

In every script the `scribe-test` daemon is the client stand-in: `daemon stop` is the client going away and `daemon start` is a fresh client that must re-attach.  sends `Hello { window_id: None }` so  adopts the unconnected window-with-sessions, which is what makes every re-attach flow below possible.

`tests/e2e/func/session-exit-status.sh` covers the child-exit watcher's reporting. It runs `exit 42` in one session and asserts the code arrives verbatim, then `exec`s a `sleep` over a second session's interactive shell — which ignores SIGTERM — and `kill -TERM`s the pid it printed, asserting a signal 15 termination rather than an exit code. A third session backgrounds a HUP-ignoring subshell before exiting, so a descendant still holds the slave fd and the master never ends: the exit is observable only through the watcher, and the script asserts the real code still arrives. A settle window and a re-assertion of all three sessions prove no second `SessionExited` follows.

`tests/e2e/func/attach-lossless.sh` covers detach/reattach with output *in flight*, which is the only condition the snapshot/install window is visible under. It backgrounds a 6,000-line burst in the session, cycles `daemon stop` / `daemon start` / `session attach` across three rounds, then lets each round drain and closes on `replay assert-matches`. Because the replayed view is the last replay plus every `PtyOutput` byte after it, a chunk lost in the attach window shifts it against the server's screen permanently and a duplicated flush shifts it the other way — neither survives the comparison, while `RequestSnapshot` alone stays green for both. This stronger case subsumes the retired idle reconnect smoke.

`tests/e2e/func/hot-reload.sh` covers server `--upgrade` under a live client: it snapshots a session, stops the daemon, runs  (fd handoff to the new server), then reconnects and asserts the session, its background job, and its on-screen scrollback all survived the graceful handoff. Between the two it requires the successor's `upgrade-status` file to read `ready` with the new server's PID, which is the only check that sees across the contract between the server binary and Debian `postinst` (see [[server#Server#Handoff#Installer status file]]).

`tests/e2e/func/handoff-truecolor.sh` covers the same `--upgrade` with a screen the replay decoder used to choke on. It paints 60 rows of per-cell 24-bit fg/bg — every cell forcing its own SGR run — and asserts the truecolor cell count is unchanged across the handoff, so a decode that failed and left [[server#Server#Handoff#Session Replay Encoding|restore_from_handoff]] with no legacy snapshot to fall back on shows up as a blank grid rather than passing quietly. The regression proof lives in the Rust round-trip tests, which size the fixture against the retired bound directly; this script is the end-to-end confirmation on a disposable server.

`tests/e2e/func/upgrade-output-continuity.sh` upgrades under output that never goes quiet: two writers print a numbered line every 100 microseconds, one of them wrapping each line in its own DEC 2026 begin/end pair, and the new server's screen and history for each session must hold every number once, in order, with no row that is the tail of an escape sequence drawn as text. The script records a printed line from each writer before requesting the upgrade. Each history must contain that line and continue past the old server's exit, even with logging disabled. This checks that the old server's readers stop before the snapshot and stop between sequences ([[server#Server#Handoff#Reader Pause]]).

`tests/e2e/func/cold-restart.sh` covers the **server** half of cold-restart recovery: every session, its scrollback, its terminal geometry, and its background jobs survive the client going away entirely. It opens three sessions with distinct markers, resizes one to 132x50, starts a background job, then disconnects the client (`daemon stop`) while the server keeps the sessions. A fresh `daemon start` must re-attach all three; the script asserts each replayed and accepts input, the resized session still reports 132 cols, and the background job survived.

It is deliberately **not** the oracle for the client's own restore. The daemon has no window, no layout and no restore store, so it can neither write a `RestoreStore` snapshot nor replay one — a green run here says nothing about `--restore-child` fan-out or window geometry persistence. Those are asserted against the real client process by .

### Failure-Path E2E

Degraded-path coverage proves launch failure is bounded and real-client server-loss recovery works without touching the user's live server.

`tests/e2e/func/failure-server-down.sh` covers server-down-at-launch and adoption failure. With the server stopped, `daemon start` must return non-zero within its bounded socket wait rather than block, because  fails its initial `ipc::connect()` and the client socket never appears. It then recovers, creates a session, and — from that same daemon, with that session's `SessionCreated` already heard — asserts that adopting a nonexistent session id errors (the server sends no `SessionCreated` for it, so the attach wait times out) without crashing the still-usable client. An attach is confirmed only by a `SessionCreated` naming its own session that arrives after the request; the daemon counts those frames per session.

Mid-session loss belongs to the real GPUI lifecycle suites: `tests/e2e/visual/server-lifecycle.sh` covers failed connection diagnosis and autostart, while `tests/e2e/visual/cold-restart.sh` kills and replaces the disposable server and proves the client restores usable windows and panes. The retired daemon-only socket-loss script mainly tested the harness command socket.

## Visual E2E Tests

Visual end-to-end tests run the real `scribe-client` window headlessly (`docker/Dockerfile.visual`) and assert against screenshots written to `/output`.

### Shared helper library

`tests/e2e/visual/lib.bash` holds the X11 and log helpers the visual scripts used to copy into each file. A script sources it first, so a helper the script defines itself still replaces the shared one.

It defines `find_window`, `focus`, `send_keys`, `shot`, `count_log`, `last_log_line`, `wait_for_log_growth`, `launch_client`, `wait_for_client_exit`, `pixel_diff`, `window_ink` and `oracle`, each with the body most scripts already carried. The 46 scripts that source it dropped only local definitions that bash prints identically to the library's (`declare -f`; arithmetic spacing and the order of bare `local` names aside), so no script ended up with a different helper. Helpers call each other by name at run time, so the shared `focus` uses a script's own `find_window` when it has one.

A script whose rig needs something else keeps its own definition after the source line: a different settle time, a window looked up by name, geometry cached in `WIN_*`. `focus` is the least shared for that reason — 9 scripts use the library's and 36 keep one of 25 other bodies. `FOCUS_SETTLE_S` (0.8 s) is where the wait after activating a window is tied to the client's 300 ms `REACTIVATION_DEBOUNCE` in `crates/scribe-client/src/x11_focus.rs`, which swallows keys sent sooner. Eighteen local `focus` copies still sleep 0.3 s, on that debounce rather than past it; moving one onto the shared helper lengthens its waits and needs its own run.

### Collapsed CI run bar visual contract

`just e2e-visual-ci-run-bar` checks the approved collapsed trace against a live client in a `--network none` container; `just e2e-visual-ci-details` separately checks expansion and interaction.

#### Public push state progression

A watched local repository pushes four heads while a loopback Actions fixture returns running, passed, failed, cancelled, and stale states.

Grayscale pixel masks require each state to retain both its glyph and word without relying on color.

#### Forty-pixel frame stability

The single-row running fixture moves the grid down by 40px without changing columns, marker cells or terminal pixels. It checks the background and one-pixel ownership underline below the 36px tab bar.

The pixel comparison starts inside the pane, after its 6px margin and 1px border. Inserting the band separates the active tab from that border, so the join itself should change. This fixture does not verify wrapping.

`docker/entrypoint-visual.sh` starts Xvfb, an `openbox` window manager, `scribe-server`, the daemon, and the GPUI client, then runs the test script. The image also ships `scribe-hook-helper` and the entrypoint exports `SCRIBE_RUNTIME_DIR`, so a test that needs a provider event (task label, AI state, context %) drives the real hook channel instead of forging a frame. The image pins `VK_ICD_FILENAMES` to lavapipe's software Vulkan ICD (shipped in `mesa-vulkan-drivers`) so the client renders deterministically with no GPU, and sets `SCRIBE_DISABLE_ANIMATIONS=1` so consecutive frames are byte-identical. Tests drive the client through `xdotool`/`xclip` and capture frames with `scrot`. An optional `SCRIBE_EXTRA_CONFIG` env var seeds `config.toml` before the *server* starts so a test can exercise opt-in settings (e.g. `terminal.paste_confirmation`); the shared-pane rig appends to the same file, which is why both are written up front rather than one clobbering the other. `SCRIBE_VISUAL_APP=settings` swaps the client launch for `scribe-client --settings` (logged to `/output/settings.log`) so the settings window can be driven as its own app, and `SCRIBE_SEED_TRUST=1` plants a trusted network and an approved device into the server's LAN trust stores before it starts.

The client's stderr is redirected to `/output/client.log` and its pid and log path are exported as `SCRIBE_CLIENT_PID` / `SCRIBE_CLIENT_LOG`, so a script can assert on runtime behaviour that leaves no pixels behind and can prove the process never restarted. `RUST_LOG` defaults to `scribe_server=info,scribe_client=info` so those client lines are actually emitted.

The server's output is captured the same way: the entrypoint exports `SCRIBE_TEST_SERVER_LOG=/output/server.log`, which  honours when it spawns `scribe-server`, and re-exports it as `SCRIBE_SERVER_LOG` for scripts. That is how a test proves a *client-to-server* message crossed the wire — the server logs the window id it received it on — rather than trusting the client's own "I sent it" line.

The test script's own output goes to `/output/result.log` by plain redirection, and the entrypoint streams that file to the container's stdout with a `tail -f` it owns and kills. It must never be a pipe: every process a test backgrounds inherits the test's stdout, so while the run was `timeout … | tee /output/result.log`, a single orphaned `scribe-client` held the write end open, `tee` never saw EOF, and the container hung forever *after* the test printed PASS — `TEST_TIMEOUT` bounds the test process, which had already exited. A file descriptor on the log blocks nothing, so an orphan can no longer wedge an unattended run, and the entrypoint reaps stray clients once the test returns. A script that relaunches the client still owns that process; `tab-window-chords.sh`, `pane-workspace-layout.sh`, and the restore suites kill and reap every client they start.

The GPUI client sets its X11 `WM_NAME`/`_NET_WM_NAME` to `Scribe` via  so `xdotool search --name "Scribe"` can locate the window for focus and capture.

`openbox` is required, not cosmetic:  runs on the client's live key path and suppresses synthetic key input whenever `_NET_ACTIVE_WINDOW` does not name the client window, and only a window manager sets that root property under Xvfb. Without a WM, `xdotool`-driven visual tests cannot type.

Screenshots are taken full-screen because a Vulkan surface may not be readable per-window, so any test that measures pixels must crop to the client window first. The WM title bar is a saturated light blue that on its own clears a "hundreds of colored pixels" threshold — an uncropped measurement passed for months over a completely black grid.

### Beads card-detail fixtures

`just e2e-visual-beads-detail-fixtures` proves a clicked board card requests and renders the mock-approved detail fixture matrix.

#### Panel midpoint follows the active terminal region

The visual fixture derives loading and resolved panel bounds from screenshots and requires each midpoint to match its one-pane terminal region within one pixel, preventing a lane-anchored arrival jump.

`tests/e2e/fixtures/beads-card-detail.json` stores five direct server messages:
a loading board plus closed, blocked, comment-clamped, and hidden-count detail
replies. The run mounts and directly reads
`.impeccable/mocks/beads-card-detail.html`, substitutes the live workspace id
and refresh time, then sends records through `scribe-test share-inject` under
`--network none`.

The loading message paints its five-card board, revealed by hovering the
titlebar's Beads mark. The shared image oracle's `badge-center` finds that
mark by shape rather than colour: it wears the workspace's name-hashed palette
accent, which the active tab's edge and the pane ring share, so the hard-coded
blue it once searched for stopped matching when chrome adopted the accent
(scribe-mo9v). The script clicks the Backlog
card, requires `RequestBeadsIssueDetail` on the wire tap, and captures the
card-derived loading head and placeholder before injecting the matching reply.
It rejects any dropped detail message. At text scale 1.0, its screenshots derive
the mock's 560px loading and settled panel bounds, require both midpoint values
to match the active terminal region, and require no horizontal arrival jump; the
panel remains 4px below the board. Sampled pixels assert the spine node and
halo, run-in heads, status-rail break and stop-short gap (measured against the
empty band under the rail, since the rail row's own majority can be the
hairline), empty-field row
omission, epic hue, priority ink, and two-line/newest plus one-line/older comment
clamp. Clicking the newest comment must expand and restore that folded shape.
Hovering the identity ID must reveal only its copy glyph, measured inside the
panel crop because the status bar's live graphs tick between any two window
captures; one click writes the full ID, and a clipboard sentinel installed
afterward survives later frames. The
same run captures the loading, closed, blocked, comment-clamped, and hidden-count
variants, reopens after Esc, close-mark, and backdrop dismissal, then requires a
visible close notice for both a missing detail and a workspace whose board changes
to `NotDetected`.

The run then opens a short navigation fixture,
requires a dependent click to send one fresh detail request, proves the source
ID remains before the reply, and injects the matching response before requiring
the target ID. The matching unit seam is
[[crates/scribe-client/src/beads_panel.rs#BeadsPanels#navigate_to_dependent]].

Rust build-model tests cover the complete anatomy, omission of every sparse
section, closed facts without verbs, blocked upstream-node count, hidden-count
line, open-detail verbs, and the board palette's 4.5:1 panel-text floor.
The renderer consumes that model, so these checks exercise production section
selection rather than a parallel fixture description. Lifecycle unit tests pin
the 400px no-open boundary, 0.8 and 1.6 text scales, minimum and maximum board
height samples, workspace-edge and remaining-height clamps, exact 120ms final
animation frame, loading head, lane re-anchoring, independent regions, and both
automatic-close notices.

State tests also require
the ID intent to drain exactly once and dependent navigation to ignore replies
for another workspace or issue until its matching response can swap and
re-anchor the panel. The server-side companion gate is
[[crates/scribe-server/src/ipc_server.rs#beads_detail_request_root]]. It keeps
remote, shared, and foreign-window requests outside the detail loader.

This fixture matrix complements
[[test#Test Harness#E2E Functional Tests#Real Beads Board Refresh]]: injected
messages isolate every visual and lifecycle state, while the real-bd run proves
the same typed request and response across discovery, subprocess, parser, IPC,
paint, and clipboard boundaries.

#### Guarded status and claim intents

Each status target and native claim carry fresh status and assignee guards from the loaded detail.

The tests also require an inline edit to enter that same guarded queue and pin
`clear_defer: false` so a rail status change cannot silently alter a deferred
issue.

#### Close undo deadline

Applied native close replaces the panel with a guarded undo action for exactly five seconds.

The inside-boundary case sends `UndoClose` with closed status and the captured
assignee, while the exact deadline queues no write.

#### Write capability and closed issue gates

Missing write capability and closed issue detail expose no actionable panel verbs.

Both cases reject status, claim, and close before any intent reaches IPC.

#### Conflict result notice

A guarded-write precondition failure tells the user someone else won and requests fresh detail.

The panel stays open so the authoritative detail reply can replace stale
guards without losing the user's context.

#### Priority type and label editing

Priority and type rows unfold exclusively and each accepted choice sends one typed write with fresh detail guards.

The type list matches the official bd built-in enum. Label edits compose comma or
whitespace-separated words into one stable, deduplicated `SetLabels` value.

#### Persisted picker repaint

A picker selection leaves visible detail unchanged until the authoritative detail reply arrives.

Applied writes request detail refresh, and only that reply replaces the shown
priority, type, or label value.

#### Comment composer authoritative refresh

The newest-comment composer emits guarded `AddComment` without painting a local thread row.

An applied result requests fresh detail while the prior comment list remains
visible until that matching authoritative reply arrives.

#### Write failure notice lifecycle

A failed issue write paints one coral-toned toast until five seconds pass or a later write succeeds.

The exact expiry removes the notice. The next applied result clears it early
before requesting fresh detail.

#### Hovered toasts hold

A toast under the pointer outlives its five seconds and lingers two more once the pointer leaves, while its Undo still lapses at the exact deadline.

The held close toast refuses Undo at the deadline, keeps its words up
without the button, and leaves only after the linger. A hold that never hears
the pointer leave still ends at its 30-second cap. The headless close-mark
probe beside it moves a real pointer onto a painted toast and requires the
hold, so the wiring is proved as well as the state.

#### Write failure notice copy

A failure toast names the action that failed and gives bd's reason as one sentence; nothing shaped like JSON reaches it.

The server framing and a leading `Error` label are stripped, the first line
is sentence-cased and ended, and an overlong reason ends in an ellipsis.
JSON, bare status text, and blank reasons yield no sentence, so a raw
envelope forwarded by an older server leaves the toast saying "Beads
reported an error, so nothing was saved." with no brace anywhere in its
accessible name. The server half is
[[crates/scribe-server/src/beads_board.rs#bd_error_message]], whose unit
test replays real bd failure output.

#### Write timeout convergence

Both client deadline expiry and the server's timeout result force board and detail reads.

The client deadline fires at 15 seconds, not before, and releases the unknown
in-flight write so authoritative state can replace it.

#### Reconnect write reconciliation

The first ready board snapshot after reconnect settles an unknown in-flight write exactly once.

Reconnect asks for that board, releases the write on the first snapshot, and
rereads the open detail without replaying reconciliation on later snapshots.

### Shared-pane rig

`SCRIBE_SHARED_PANE=1` (`just e2e-visual-shared <script>`) is how a visual test gets a live pane that BOTH the GPUI client and `scribe-test` can see. Without it the client is blind to the harness's session and the harness is blind to the client's.

By default `docker/entrypoint-visual.sh` launches the client, which bootstraps its own visible login shell, and only then runs `scribe-test session create`. The server sends `SessionCreated` solely to the connection that asked for it, so the client and daemon still cannot see each other's sessions: the window renders one pane while the test drives another. Before fresh-window bootstrap, that window was an empty grid, which made the emoji check a false pass and left the reconnect capture unasserted.

Under `SCRIBE_SHARED_PANE=1` the entrypoint instead seeds `[remote] sharing_mode = "free_for_all"` into `config.toml` *before* the server starts, creates the session first, reads the daemon's window id with `scribe-test daemon window-id`, and passes it to the client as `SCRIBE_JOIN_WINDOW`. The client's `Hello` names that window and sets explicit join intent, the server resolves it as a local additive share join (), and the client's `AttachSessions` ADDS its sink alongside the daemon's. Both stay attached: the window under the camera shows the pane, and `scribe-test send` / `wait-output` / `snapshot` still work against it. `free_for_all` (rather than `shared_single_typist`) is the mode because both participants must be able to type — the harness through `KeyInput`, the user's simulated input through the client.

The entrypoint gates on the client's own `attaching to session` line before running the test body, so a script never drives a window that is still an empty grid — a state no screenshot can distinguish from an idle pane.

### Server-upgrade reattach oracle

`tests/e2e/visual/server-upgrade-reattach.sh` proves the running GPUI process redials after a real `scribe-server --upgrade` handoff and reattaches its rendered session without a client relaunch.

The shared-pane rig keeps the test daemon and visible GPUI window on one session. The script records initial topology and attach log counts, upgrades the live server through , then requires both counts to advance while the original `SCRIBE_CLIENT_PID` and `Scribe` window remain alive. Because the harness daemon's own stream ends with the old server, the final oracle types a sentinel through the surviving GPUI window and requires a substantial terminal-body repaint after the replacement connection completes `Hello` / `ListSessions` / `AttachSessions`.

### Codex reattach announces no grid

`tests/e2e/visual/codex-reattach-size.sh` proves the [[client#Client#GPUI Client Spike#Hot Restart Reattach#Codex reattach defers its grid|Codex 0x0 exception]] survives a real reconnect of a live window: the attach announces no grid, no resize rides in behind it, and the pane's real grid follows as an ordinary publish.

It runs on the [[test#Visual E2E Tests#Shared-pane rig|shared-pane rig]] so `$SESSION` is the pane the photographed window renders, fires `scribe-hook-helper --provider=codex_code` events to make the server call that session Codex, and upgrades the server the way the [[test#Visual E2E Tests#Server-upgrade reattach oracle|server-upgrade oracle]] does — the one reconnect in the harness that reaches `reattach_visible_sessions` with a non-empty attached set. The assertions read the client log's own attach and publish lines.

Two things it deliberately does not prove. There is no Codex binary in the image, so the provider is faked through the hook channel exactly as `tests/e2e/func/ai-context-thresholds.sh` fakes it and no Ink process is ever asked to repaint. And the oracle is the log rather than the recording wire tap: the tap moves `server.sock` aside to interpose itself while a handed-off server binds that same fixed path, so the tap and an upgrade cannot coexist.

### Codex metadata survives update and cold replay

`tests/e2e/visual/codex-targeted-resume.sh` (`just e2e-visual-codex-targeted-resume`) proves a real client retains exact Codex launch metadata across update, warm reattach, and cold replay.

The client first opens generic Codex resume through Ctrl+Alt+E, then a real hook event supplies the conversation id. After production server handoff, a fresh client reattaches to the retained PTY and must rewrite the snapshot with the same launch id, provider, resume mode, and conversation id. A cold server restart leaves the snapshot as the only launch intent; the opt-in recording stub must receive exactly `codex resume <conversation-id>`, not a shell or generic picker.

### Color emoji renders in color

`tests/e2e/visual/color-emoji.sh` proves color emoji render in color rather than as monochrome/tinted glyphs — the US3 headline parity item promoted to an automated visual check.

It runs on the , so the emoji it sends through `scribe-test` reach the window it photographs. It prints a grid of solid color-block and pictographic emoji, waits for the sentinel to echo back on the PTY, crops the capture to the client window, and asserts via ImageMagick's HSL saturation channel that a strongly-saturated pixel count clears a floor. A monochrome/tinted fallback tints every glyph the pale foreground color, so its saturated-pixel count collapses to near zero.

A lit-pixel phase runs first and fails separately when the window holds no pane content at all. Both guards exist because this script previously reported ~980 saturated pixels — comfortably over its 300 floor — against a completely black grid: the client was attached to nothing, and every one of those pixels came from the openbox title bar outside the window crop.

### Paste confirmation blocks risky bytes

`tests/e2e/visual/paste-confirmation.sh` runs on the shared pane and verifies the spec-011 paste gate end to end.

A single-line paste carrying an escape byte paints the confirmation and remains absent from the PTY before and after Escape. A plain single line reaches the PTY directly.

The gate only asks about a pane that has not enabled bracketed paste, so the script first runs `cat -v` there. It waits for the client to log that the shared session is in a pane before typing, and requires the shell's echo of the command before going on: typed earlier the keys were lost, the shell kept bracketed paste on, and the paste going through as designed was reported as a gate failure.

### An unparseable config starts the client fail-closed

`tests/e2e/visual/config-fail-closed.sh` appends invalid TOML to the config, whose intent was `paste_confirmation = false`, and drives the real client.

The client logs a fail-closed start, a paste carrying an escape byte into `cat` paints the confirmation dialog although the setting could not be read, and Escape removes it with nothing delivered. A client that fell back to the defaults would have pasted without asking.

### Overlay actions run for real

`tests/e2e/visual/overlay-actions.sh` verifies that real palette and context-menu choices have observable effects, and that blank-grid menus contain no extra demo row.

The script right-clicks blank grid and requires no rendered text in the row below Copy / Paste / Select All. This catches the former unconditional demo row through the actual window, not just the pure menu model. It seeds the disposable X11 clipboard with a marker without a newline, clicks Paste, and requires both the exact PTY echo (`scribe-test wait-output`) and new lit pixels in the pane. Test data belongs in the test clipboard, never in production menu assembly.

For [[client#GPUI Overlays#Overlay Action Routing]], the script also confirms the palette's "New Tab" row and waits for `opened a new tab`, which follows a real `CreateSession` / `SessionCreated` round trip. "Open Settings" must produce both `opened the settings window` and a mapped X11 window named "Scribe Settings".

The shared-pane rig keeps `scribe-test` and the client attached to the same session. Phase 0 confirms that pane is painted; menu coordinates are calibrated against the captured frame so a layout change fails rather than silently missing the target.

### In-app settings entry points

`tests/e2e/visual/settings-entry.sh` (`just e2e-visual-settings-entry`) is the app-level oracle for the `settings` parity row: it drives the running terminal window and asserts a second top-level window really maps (see ).

The settings window was complete and unreachable for the whole rebuild — `KeyAction::OpenSettings` hit a swallow arm — so the only evidence that matters is a window on screen, which no `#[gpui::test]` can produce. The phases drive the real client through XTEST and count windows titled "Scribe Settings", the exact title  sets. Before the first open, the test seeds a 3520×2424 physical-pixel legacy geometry and requires the mapped client to use the compact 1040×720 fallback instead of filling the work area. `ctrl+comma` (the `settings` binding's Linux default) must map that window and paint it; pressing it again from the terminal window must leave the count at one and log the focus line only the retained handle path writes; the palette's "Open Settings" row and the status-bar gear must reach the same handler with the same no-duplicate result.

Geometry comes from `xwininfo`, not `xdotool getwindowgeometry`: openbox reparents the window into a decorated frame and xdotool reports that frame's origin and size, so a frame-relative gear click would be offset by the decoration and miss the band. The gear offset is derived from [[crates/scribe-client/src/status_bar.rs#StatusBarMetrics]] at the 36px default band: a 14px edge, 4px of controls padding, and a fixed 28px control width, which puts the gear div at `width - 18 - 28 .. width - 18` — the gear moved there when the titlebar button was retired during the status-bar consolidation. The phase clicks that rect's centre, so it depends on the band's declared geometry rather than on the advance the container's font gives `⚙`, and fails on a real status-bar layout change rather than on font metrics.

#### Numeric steppers accept exact entry

The Appearance > Font size phase stores exact entry `23`, not the step-only
result `16.0` the same keystrokes produced when the number was an inert label.

It also proves Tab out of the field commits `22` and reloads the server,
non-numeric and out-of-range text leave config at `23` with visible inline
rejection, Escape drops the rejected text and repaints the saved number, and
Left steps the reclosed stepper — the arrow the open field swallows. The
`numeric_inline_entry_parses_finite_bounded_json_numbers` window unit test
covers integer and decimal conversion, non-numeric and non-finite input, both
bounds, and precision, and
`numeric_inline_entry_applies_to_integer_and_float_settings` pushes converted
values through `apply_config_key` so a float-shaped number cannot reach a
`u16` setting.

#### Workspace roots edit and apply live

The live regression keeps rejected input editable, proves typed roots persist and remove live, maps the native directory chooser, and verifies cancellation changes neither config nor server reload count.

#### Workspace badge colors edit and reset live

The settings regression opens the selector, applies a keyboard preset and a pointer hue/custom-palette color, rejects invalid exact RGB, proves Escape and Tab close exact entry, saves canonical `#rrggbb` live, and restores defaults.

### Settings theme picker

`tests/e2e/visual/settings-theme-picker.sh` drives the Colors page against the running client and checks pixels, TOML state, and the live config watcher.

#### Preset preview and filter

Typing Dracula narrows the open preset menu to a row whose preview tile is Dracula's own: a 112x22 line of terminal in its ground, ending in a 5x11 block cursor in its foreground.

The locator searches the whole capture, and each call is checked where it runs, because `read` succeeds on an empty here-string and once let a missing row pass as found.

#### Held preset press stays inside the menu

A Dracula pointer press held across a frame keeps the deferred menu open, leaves covered Colors rows inert, then persists once on release without opening a color selector.

#### Keyboard apply persists once

Enter opens Preset, Down highlights the filtered Dracula row, and Enter applies it without pointer selection, writes `appearance.theme`, and emits one client hot-reload line.

Reopening the menu must paint that row's label and check mark in the live accent `#6e8bff`, counted across the row's band against the unselected row beneath it. A closed-menu baseline would also count the Preset button's focus ring, which the open menu covers.

#### Derived swatch keeps its trigger visible

An unset First Row override paints the Dracula-derived `#232531` swatch, and opening its color menu leaves that trigger swatch unobscured.

#### Held color preset persists once

A color-preset press held across a frame keeps its deferred palette open and writes one canonical override with one live reload on release.

#### Reset omits the override key

Activating Reset after a preset write removes `appearance.prompt_bar_first_row_bg` from TOML instead of serializing an empty value.

### Keybindings record from the keyboard

`tests/e2e/visual/settings-keybindings.sh` (`just e2e-visual-settings-keybindings`) is the app-level oracle for shortcut capture: it drives the real settings window through XTEST and asserts on `config.toml` and the client's log.

Unit tests pin the combo grammar and the conflict rule, but they cannot prove that a keystroke pressed at a real X server reaches `capture_keystroke` instead of the settings window's own Ctrl+K and Tab handling, nor that the running client re-parses its bindings afterwards. The script reaches the rows by traversal rather than by pixel coordinates — three Tabs to the Keybindings sidebar row, Enter, then eight more to the page's first control — so a reordered nav or action list fails loudly here instead of silently recording onto the wrong row.

#### A recorded chord is written and applied live

Activating the first row must repaint it into listening state, and Ctrl+Alt+N must land in `keybindings.new_tab`.

The terminal window must then answer that chord with the `opened a new tab` line while ignoring the default it replaced — the only proof the live `ConfigReloaded` path re-parsed `Bindings` rather than only writing a file.

#### A conflicting chord is refused on screen

Recording the same chord on a second action must repaint the row with the conflict, leave both actions' bindings untouched in `config.toml`, and survive Escape without writing anything.

#### Backspace unbinds an action

A bare Backspace on a listening row must write an empty combo list for that action, which is a different config state from the unwritten key the fixture ships with.

#### The launch-only Pi row records and clears like any other

`new_pi_tab` must record `ctrl+alt+p`, clear on Backspace, and take the chord back, four Tabs past `new_claude_tab`.

Pi is a first-class provider but [[client#Client#GPUI Client Spike#Tab Strip And Key Dispatch#A tool tab binds to its tool|launch-only]] — there is no resume row beside it — so the settings page owes one ordinary keybinding row rather than a second resume surface. Three captures on that row prove the write path routes the new key instead of dropping it silently.

The live half needs more than a tab appearing: the terminal window must produce a real `pi` invocation on the recorded chord and none on the `ctrl+alt+z` default it replaced, so the stub's own record — not the `opened a new tab` line — is the assertion.

### The settings scrollbar is a control

`tests/e2e/visual/settings-scrollbar.sh` (`just e2e-visual-settings-scrollbar`) is the app-level oracle for the settings content pane's overlay scrollbar: it drives the real window through XTEST and reads the thumb straight out of the pixels.

[[client#Client#Scrollbar]]'s own `#[gpui::test]` suite already proves the geometry — `hit_test_scrollbar`, `hit_test_thumb`, `offset_from_track_click` and `offset_from_drag` all have unit tests, and they were green the whole time the settings pane painted a thumb that answered nothing. The gap is reachability in both directions: that a real pointer press lands on the settings window's handler rather than on the control it is painted over, and that the invisible overlay does *not* eat presses on a page with nothing to scroll.

Every measurement comes from a 32px strip cropped off the content pane's right edge, the only region the overlay writes into — the rows are laid out inside the scroller's 44px padding, so no glyph ever reaches it. A helper reports the box of pixels brighter than the strip's own ground as count, painted width, top edge and centre column, and each gesture is aimed at the thumb the previous capture actually found, so the script carries no constant for where the scrollbar sits. Keybindings is the overflowing page (60 action rows) and Releases the page that fits (two rows under one heading); both are reached by Down-key traversal from the inert sidebar footer, never by a pixel offset.

The recipe passes `SCRIBE_DISABLE_ANIMATIONS=0`, deliberately unpinning the image default. That switch flips GPUI's global reduce-motion flag, and `tick_content_scrollbar` honours it by pinning the thumb fully opaque and requesting no animation frames — so under the image default there is no idle fade to stop and no hover width lerp to observe. Nothing this script asserts is a byte-identical frame comparison, so motion stays on for this one suite.

Six phases run in order. An overflowing page must paint a thumb and then fade it out on its own. Parking the pointer in the hit zone must bring it back at least two pixels wider and hold it there past the idle delay. Pressing the thumb and dragging down must move the thumb down with the pointer to within whole-pixel rounding *and* repaint the page — the thumb alone would prove the overlay and not the scroll. Holding that drag across the fade delay must leave the thumb painted. Releasing and clicking the track below the thumb must jump both the thumb and the viewport. Finally, on the page that fits, the strip must hold no thumb at all and a press where the hit zone would be must clear the keyboard focus ring — the ring is cleared by the window root on any left press and the scrollbar stops propagation whenever it consumes one, so a ring that survives is a press the invisible overlay ate.

### Tab and window chords reach their actions

`tests/e2e/visual/tab-window-chords.sh` is the scripted oracle for the `close_tab` and `new_window` parity rows, which were unreachable in the running client while their headless coverage stayed green.

Both chords were claimed by  before the binding dispatcher ever saw them, so only the live window can prove the fix. The script presses `ctrl+shift+q` and waits for the `closing the active tab` line that  alone writes, then presses `ctrl+shift+n` and requires both the `opened a new terminal window` line and a second mapped X11 window — a log line alone would not distinguish "the action ran" from "a window actually appeared". A third phase opens the close dialog on its relocated `ctrl+shift+d` and asserts the frame really repainted, so moving the overlay off `close_tab`'s default did not strand the surface. It reuses the session-adoption preamble documented under .

#### Ctrl+Alt+Z opens one Pi tab that starts like a plain tab

The chord must produce exactly one new tab. Its `pi` stub records ordinary rc startup, `PATH`, `TERM_PROGRAM`, focused CWD, and no argv.

The rc fixture defines a `pi` function that exports a unique marker before forwarding to the stub, proving the launch resolves Pi in shell command position rather than as Bash's `exec` argument.

No `SCRIBE_RESTORE_ENV_DELTA_FILE` may survive into that environment either, since the launch consumes the staged delta on its way through. The harness-local suspend-capable `pi` stand-in is what makes any of that observable — it dumps its argv and environment, then stays alive so the tab has a live process in it. The CWD assertion is the reason the phase types a `cd` first and reports it by hand: this image ships no shell-integration scripts, so nothing else emits an OSC 7 and the pane's directory has to be something other than the server's `$HOME` fallback or the two are indistinguishable. The tab count is asserted as *exactly one* rather than "at least one", because a chord reaching two handlers is the failure this row exists to catch.

#### Launch-only Ctrl+Z routing and lifecycle

Production routing tests cover protected press, 128 held repeats and paired release across focus/modifier changes in legacy and Kitty event modes. Native shells retain exact 0x1a; configured actions and extra modifiers retain precedence.

`handle_root_key_down_ctrl_z_press_repeat_and_release` in [[crates/scribe-client/src/main.rs]] invokes the live root router and release handler against an outbound IPC sink. `handle_root_key_down_ctrl_z_preserves_native_boundaries_and_owners` in [[crates/scribe-client/src/main.rs]] covers unknown/manual origin, modified chords, configured action and overlay ownership. The headless host supplies detached configuration and no native X11 handle, but runs the production handlers and registered root listeners.

`dispatch_server_message_ai_launch_origin_reconciles_every_inventory_and_exit` in [[crates/scribe-client/src/main.rs]] covers creation fallback, attach echo isolation, every inventory refresh, observed Pi downgrade and true session removal. `pending_create_origin_tracks_replay_values_and_rolls_back` in [[crates/scribe-client/src/ipc_bridge.rs]] checks fresh/resume and legacy Pi outgoing intent plus enqueue rollback. Server launch, attach, live handoff and map/legacy-decoder regressions retain the same independent origin. Current handoff transport is named-map-only; positional decoder fixtures do not expand accepted versions. The origin reconciliation, rejected-create and lost-acknowledgement reconnect tests reuse the common typed-launch fixture `suspend_test_launch`.

`dispatch_server_message_rejected_ai_then_plain_ctrl_z_stays_native` and `dispatch_server_message_rejected_plain_then_ai_origin_stays_unknown` in [[crates/scribe-client/src/main.rs]] dispatch server rejection and successive old-shape create replies before invoking the real keyboard router. They require exact native 0x1a and no true or false origin from the skewed FIFO. `serve_connection_lost_create_ack_reconnect_keeps_only_proven_origin` uses framed in-memory streams through the production reader and writer: a fully written create loses its acknowledgement, queued creation still reaches the next connection, unknown origin stays native, and retained session origin plus server true/false inventory remain authoritative.

`just e2e-visual visual/tab-window-chords.sh` now uses a raw-input Pi stand-in that records receipt of Ctrl+Z and suspends its own foreground job group if it receives it. Press/hold/release must leave the exact launched session responsive to subsequent input, then ordinary provider exit must finalize it. Existing wrapper marker, argv and CWD checks remain. Separate real Pi/Claude keyboard-only checks require disposable isolation and record versions; the stand-in is not a substitute for that acceptance.

#### Quitting Pi ends its tab

Ctrl+C must make the server finalize the exact session the stub reported through `SCRIBE_SESSION_ID`.

Pi runs in shell command position, then the shell exits with Pi's status, so quitting it still closes the tab rather than dropping the user at a stray prompt. Asserting on the session id rather than on a count is deliberate — an unrelated pane dying elsewhere in the window must not be able to pass this phase. The environment carries the full UUID while the server logs `SessionId`'s prefixed short form, so the phase derives the log id rather than matching the two directly.

#### Typed Pi restore regressions

Focused unit regressions cover structured and legacy Pi launch representation beyond the visual launch.

Both forms require Bash/Zsh/unknown-shell `pi; exit $?`, fish `pi; exit $status`, nushell `pi; exit $env.LAST_EXIT_CODE`, and PowerShell's existing `pi` command form. Zsh and fish assertions retain the restore-delta preamble. Structured Pi resumes only a named session file, as `pi --session '<file>'` quoted for the shell; a resume that names none is the fresh `pi`. A warm `SessionInfo` seeds client metadata and reconstructs `LaunchKind::ShellTool`; named handoff serialization round-trips `ShellTool::Pi` while older payloads default it to none; request normalization discards a simultaneous legacy command with precedence `ai_launch > shell_tool > command`. Structured provider compatibility and the v8 handoff gate are covered separately by [[test#Test Harness#Pi Provider Compatibility]].

### Tab mirrors open, repaint, type, and pin

`tests/e2e/visual/tab-mirror.sh` (`just e2e-visual-tab-mirror`) drives a tab mirror through the shared-pane rig, so the tab's output and the mirror's keystrokes are observable on one session.

The hover magnifier is located as the only difference between a resting and a hovered titlebar capture, so the test proves it shows only on hover and clicks exactly where it painted. The mirror must open centred over its window with `_NET_WM_STATE_ABOVE` set, repaint when the session prints, and deliver typed keystrokes that `scribe-test wait-output` sees evaluated. Its strip's pin switch must clear and restore that state, and its close button must close the mirror without touching the terminal window. A resize must publish no new pane grid, proving the mirror re-wraps instead of resizing the tab's PTY, and a reopened mirror must open at that resized size, centred over the terminal rather than where the last one was dragged, with the size saved to `mirror_state.toml`, then close once its session exits. The container's X11 has no compositor, so this run exercises the window-manager-frame fallback; the client-side frame is only drawn where a compositor grants it. See [[client#Client#GPUI Titlebar#Tab mirrors]].

### Tab switching is live

`tests/e2e/visual/tab-switching.sh` proves live tab switching and post-click typing by driving keyboard shortcuts and titlebar clicks in a two-tab window, then requiring matching `AttachSessions` frames plus typed output from the active session.

The wire assertion matters because the first symptom was not "the underline failed to move" but "the running pane never switched", and the second was subtler: after a titlebar click, the right session was attached but typing stayed trapped in the chrome. The script starts from the shared-pane rig so the first session id is known up front, opens a second tab through the client's own `ctrl+shift+t`, then requires `ctrl+Prior` / `ctrl+Next` and two titlebar clicks to produce `AttachSessions` for the expected session ids in turn. After each titlebar click it immediately types an `echo` into the active pane without re-focusing the terminal and waits for that output, proving the shell not only switched sessions but also restored terminal focus after pointer activation. Those two plain-strip click centres come from the captured painted-band width divided by the two observed session ids, not from the tabs' 176px flex basis.

Phase 3 also pins the announced grid. `AttachSessions` carries per-session `dimensions`, so the wire records the exact size the client asked the server to give the switched-to tab's PTY, and that must equal the width the client's own layout published for the pane it lands in — recovered from the `published a pane's grid size` log line. Before [[lat.md/client#Client#Input#Resize Coordination#Attach announces the adopting pane's grid]] the wire showed the two disagreeing: every session's first attach announced 120 while the layout published 119, so the replay painted wrapped at the seed width and reflowed one round trip later.

The phase guards its own oracle first. The defect announced exactly `COLUMNS`, so a rig whose pane happens to measure that same width cannot distinguish a fixed client from a broken one — the assertion would pass vacuously. Phase 3 therefore fails loudly when the published width equals the seed, demanding the container geometry change rather than the check be deleted. This container measures 119, one column off the seed, which is precisely why the guard is worth stating.

#### Pointer motion stays on the switched tab

After a keyboard tab switch, moving the pointer inside the terminal must not reactivate the hidden outgoing tab, and typed input must still target the selected session.

Phase 3 parks the pointer over the original tab's grid, switches forward, then moves eight pixels. It rejects any new attach for the hidden original session and checks the following sentinel's `KeyInput` frames reach only the new session. This catches stale overlapping pane bounds through the same focus-follows-mouse path that exposed the bug.

#### First replay uses selected tab prompt geometry

Switching between a tab with Scribe prompt chrome and a plain tab must paint each first `SessionReplay` at that selected tab's row count, without a corrective second geometry pass.

The script sends a real `PromptReceived` for the hidden original tab, leaving the selected second tab plain. On plain-to-prompt switch, the wire-recorded `AttachSessions` and first `SessionReplay` must agree on a row count below the plain pane's published count. On prompt-to-plain switch, both must agree on the original larger count. Checking attach and replay ordering distinguishes the first painted state from eventual convergence: the broken path attached with the outgoing tab's rows, then corrected itself through `Resize` and `RequestSnapshot` one round trip later.

The screenshot masks the theme's prompt-text colour rather than all bright pixels. The returned viewport contains ordinary scrollback text, which is valid terminal ink directly above the bar. Phase 7 keeps `ctrl+Prior` region-scoped and uses `workspace_focus_left` to cross regions before `alt+1` attaches the focused region's tab.

#### Returned tab preserves its scrolled viewport

The original tab builds history and pages up before the new tab hides it. Its prompt-geometry `SessionReplay` must leave the viewport scrolled.

Returning to the original tab then makes `shift+End` move to the live bottom. If the replay reset the viewport, that command would be a no-op.

Phases 6–10 extend the oracle to multi-workspace windows, and they are where the two selection paths stop agreeing. A live `ctrl+alt+backslash` splits the window into a second workspace region (settled on the `MoveSession` frame that re-files the seed session under the new region). Phase 7 then pins [[lat.md/test#Test Harness#GPUI Client Headless Suites#GPUI tab session strip#Digit select is workspace-scoped]] on the running client: with focus in the second region, whose only tab is already selected, `alt+1` must put nothing on the wire — an attach of the first region's tab 0 there would be the window-global indexing `TabSessions::select_in_workspace` exists to prevent. Moving the focus back into the first region with `ctrl+Prior`, which walks the strip globally and so does cross regions, `alt+1` must then attach that region's first tab. Phase 8 keeps the cross-region assertion for the path that still owns it: a pointer click on the first tab — offset past the workspace badge pill — attaches it from focus in the second region.

The client is then killed and relaunched so the fresh window rebuilds both regions from the server's persisted workspace tree (`adopt_server_topology` → `PaneShell::adopt_server_tree`), and the same cross-region click must still switch tabs on that adoption-built layout. The adopted strip's order follows the server's `SessionList`, which is not creation order, so the adopted-layout phase asserts order-independently: adoption restores tab 0, `ctrl+Prior` wraps the selection onto the last tab (the second region's), and the click on tab 0 must attach a different session than that, with every typed key routed to the clicked session. Focus assertions for sessions the client created itself run against the wire's per-session `KeyInput` frames rather than `scribe-test wait-output`, which can only observe daemon-owned sessions — a limitation that produced deterministic false failures before the oracle was switched.

`ctrl+Prior` carries the region hops because the shipped `workspace_focus_left` / `workspace_focus_right` defaults are `ctrl+alt+left` / `ctrl+alt+right`, which openbox — the window manager the visual container has to run — grabs for its own desktop switching, so they never reach the client here (see [[lat.md/test#Test Harness#Visual E2E Tests#Pane and workspace layout is live]]).

Phase 11 covers the one input shape a plain `xdotool click` can never produce: a jittered real-mouse click whose pointer travels a few px between press and release. That travel crosses GPUI's ~2 px native drag threshold (`DRAG_THRESHOLD` in gpui's `div.rs`), which engages the tab's `on_drag` and cancels the element-level click — the mechanism that swallowed every real-mouse tab click while the suite's zero-jitter clicks stayed green. The phase presses on a non-selected tab, moves the pointer 3 px in two steps while held, releases, and requires the resulting `AttachSessions` plus `KeyInput` routing, proving [[crates/scribe-client/src/titlebar.rs#TitlebarView#end_drag]] treats an engaged drag that never reordered as the click it was.

#### A split answered after its tab was left does not take the keyboard

`tests/e2e/visual/split-answer-focus.sh` asks for a split in one tab, leaves for another before the server's answer arrives, and requires what is typed next to go to the tab on screen.

The gap between a split's request and its answer is milliseconds locally, so the script widens it with the wire tap's `SCRIBE_SHARE_TAP_SESSION_CREATED_DELAY_MS` seam: the server answers at once and the frame is recorded at once, but the client receives it three seconds later. The split chord is pressed in tab 1 and the next-tab chord after it. The record proves the order from the client's side: `CreateSession`, then `AttachSessions` for tab 2, and only then the first client frame naming the split's session, which the client cannot send before the held answer has told it the id.

A marker is then typed through XTEST. Every byte must leave the client as `KeyInput` for tab 2's session, which the last `ReportWorkspaceTree` must also name as the active tab, and none may go to the session the split created. Before the fix the whole marker went to the split's session, a shell in a tab that is not on screen. It runs through the generic `just e2e-visual`.

### Pane and workspace layout is live

`tests/e2e/visual/pane-workspace-layout.sh` is the scripted oracle for the fourteen pane and workspace parity rows, whose models () passed their headless suites for the whole rebuild while the running binary never instantiated them.

A `#[gpui::test]` over the trees cannot tell "the layout is live" from "the action is an intercepted no-op", so each phase drives the real window through XTEST and asserts an effect only a live  can produce. `ctrl+shift+backslash` must log the split, pull a second session off the server, adopt it into the new pane, and republish BOTH panes at about half the window's 120 columns. Typing then has to add ink to the RIGHT half of the grid and not the left — the new pane is focused and is a separate terminal, not a second view of the first — and after `shift+ctrl+alt+Left` the same test has to come out the other way round, which is what proves directional focus moved where keystrokes go. `ctrl+Tab` must reach `cycle_pane` and return typed ink to the right pane, proving titlebar Tab traversal did not intercept the modified chord. `ctrl+shift+w` must both drop the pane locally and make the server log `session closed by client`; `ctrl+alt+backslash` must split the window into a second region and report `regions=2`. After focus returns left, `ctrl+shift+t` adds a third tab and captures the unnamed two-region strip, guarding the `left, right, left` order that previously made tab groups flow away from the workspace border.

The ink assertions crop to the grid area only, excluding the titlebar above and the status bands below, and the log assertions run against an ANSI-stripped view of the client log because `tracing_subscriber::fmt` colours field names so `field=value` is never contiguous in the file. One chord is rebound through `SCRIBE_EXTRA_CONFIG`: `workspace_focus_left` defaults to `ctrl+alt+Left`, which openbox — the window manager the container must run so the client's X11 guard sees a real `_NET_ACTIVE_WINDOW` owner — grabs for desktop switching before any application sees it. The workspace *split* on the same layer still fires from its untouched default, so the chord path itself stays proven. The script reuses the session-adoption preamble documented under .

### Workspace IPC on the wire

`tests/e2e/visual/workspace-ipc.sh` (`just e2e-visual-workspace-ipc`) is the app-level oracle for the `CreateWorkspace`, `CloseWorkspace`, `MoveSession` and `ReportWorkspaceTree` client rows and the inbound `WorkspaceInfo` row (see ).

The gap those rows had was reachability, not correctness: the window's workspace tree was live after the pane/workspace shell landed, but every region it opened was pure client-side layout and the server heard nothing about any of it. A `#[gpui::test]` over the tree passes in both worlds, so the  wire tap (`SCRIBE_SHARE_TAP=1`) records the real socket and the record is truncated at the phase boundary, making every asserted frame attributable to the action that produced it. Phase 0 is the same daemon-stop-and-relaunch preamble  documents.

`ctrl+alt+backslash` must put a `CreateWorkspace` on the wire, draw a `WorkspaceInfo` out of the real server, and make the client log that a region adopted that exact id; the same split must then report a `ReportWorkspaceTree` whose tree is a two-leaf split naming it, and the session the split seeded must be reconciled with a `MoveSession` targeting it — the session is created through the *first* region's workspace, so a client that never sends this leaves every pane filed under the window's first workspace. `ctrl+shift+w` collapses the second region and must put `CloseWorkspace` for that id on the wire and re-report a one-leaf tree.

The inbound half is injected rather than provoked, because that is what makes it an assertion about the reader rather than about the split: a `WorkspaceInfo` carrying a display name must repaint the status bar's left group, and the same frame with `name: null` must repaint it back to the original pixels. The injected accent is the server's own, echoed out of the recorded frame, so the name is the only thing that moves between captures. ImageMagick captures the focused Scribe window directly before cropping its left status-bar quarter, so another restored window cannot redirect the oracle and the bar's own 2 s sparkline resample cannot swamp the comparison.

### Workspace split bars and strip integrity

`tests/e2e/visual/workspace-split.sh` drives both split directions and verifies region tab bars plus session-exit focus integrity.

The bar oracle is the client's own `lower-region tab bars changed` log line — emitted by the strip partition whenever the bar set's shape changes, because the in-region bars paint no other externally observable trace. After `ctrl+alt+-` the latest state must name one bar with one tab, a `ctrl+shift+t` in that region must grow it to two, a delayed exit after focus moves to the right region must shrink it back to one, and exiting the attached last tab must report `none` alongside the server-side `CloseWorkspace`. Assertions read the *latest* state line, since earlier states stay in the log.

The integrity oracle counts `moved a session into another workspace region` lines: exactly one per split (each split's seed is created through the previous region's workspace and re-filed once its pane adopts it) and never one more — a growing count is the exit-refocus path dragging a surviving session across a workspace boundary. Before the delayed background exit the right pane hides its shell cursor and captures a stable frame; its terminal-grid body crop must have zero differing pixels afterwards, while `pane adopted a session` grows at most once for the background region's sibling and then stops — a tab owns its own pane tree, so the region usually swaps onto the sibling's already-populated tree and adopts nothing, and what the assertion is really guarding is the re-adoption loop. That crop takes the divider position as a percentage rather than assuming half the window: stacking a second region into the left column re-equalizes the tree by leaf count, so the divider sits at two thirds and a half-window crop reaches across it into the left column's own tab bar, which legitimately repaints when that region loses a tab. The attached last-tab collapse must add no adoption line at all, and a long command after collapse must change the surviving left pane by at least the configured routing threshold. Clicks warp the pointer window-relative but press through XTEST, because GPUI reads pointer input via XInput2 and never sees the synthetic `XSendEvent` buttons `xdotool click --window` produces — typing works over synthetic events, clicks silently vanish.

### Config live reload

`tests/e2e/visual/config-reload.sh` is the scripted oracle for the `ConfigReloaded` parity row: it edits `config.toml` under an already-running client, the user-visible scenario the headless suites cannot reach.

The script screenshots the baseline window, changes only the theme in one save, then asserts three things in order: the client logged a new `config hot-reloaded` line, the client pid is unchanged, and the captured frame is no longer pixel-identical. The settings theme-picker and keybindings suites own their richer live-reload behavior.

Tab and status geometry have their final-boundary reload oracle in `tests/e2e/visual/window-chrome-bands.sh`: one client changes `tab_height` and `tab_bar_padding` separately, then changes `status_bar_height` from 8 to 48 in the same process. Each edit grows hot-reload and pane-publication logs; measured tab rows follow their effective sum while the measured status band and published pane rows reflow without a restart.

Asserting on the log rather than on pixels alone is deliberate: the status bar's sparklines resample on a timer, so a screenshot diff on its own could pass without any reload having happened.

### X11 focus guard gates the live key path

`tests/e2e/visual/x11-focus-guard.sh` is the scripted oracle for the X11 focus guard parity row: it proves the guard is started by  on the real window and actually gates keystrokes, which no unit test over  can show.

The probe keystroke is Ctrl+Shift+U, the client-local annotation-demo cycle, so the guard's verdict is a pure pixel change inside the window and nothing can reach a PTY. That holds only while the seam is armed: `docker/entrypoint-visual.sh` exports `SCRIBE_VISUAL_TEST_SEAMS=1` for every visual script, and without it the chord is an ordinary keystroke for the PTY. The script asserts the startup line naming the guarded window id, then walks three phases: with the client active the first annotation-demo state changes the crop; with an `xmessage` window holding `_NET_ACTIVE_WINDOW` the same `xdotool key --window` keystroke leaves that crop pixel-identical and adds a `suppressed keystroke` line (proving the key was delivered and dropped, not merely lost); and after re-activation the next demo state paints.

The crop excludes the status bar deliberately — its sparklines resample every two seconds, so a whole-window comparison could never assert pixel identity.

### IME composition over XIM

`tests/e2e/visual/ime-preedit.sh` (`just e2e-visual-ime`) is the scripted oracle for the IME / preedit parity row: it proves the composition handler is actually registered on the live window.

No unit test over  can show that — the module shipped complete and unreferenced, and the failure mode is silent: every key falls through to the byte encoder and the raw latin letters land in the shell.

`SCRIBE_IME=1` starts a real input method before the client launches (`ibus-daemon --panel disable --xim`, plus `XMODIFIERS=@im=ibus`), because GPUI's X11 backend finds an XIM server through that variable and reads it once, when it builds its connection. The engine is `table:cangjie3`, whose composition is a fixed table lookup rather than a phonetic guess, so `h`-`q`-`i` (竹手戈) yields 我 every run. `--daemonize` is load-bearing: without it ibus watches the shell that launched it and exits before any engine registers. The rig also runs on the  with a UTF-8 locale exported before the server starts, so `scribe-test` reads the very pane the client types into and bash's readline will accept multibyte input.

Four phases, each asserting a different half of the wiring. Composing raises marked text in the client log — a line only the platform can produce, and only through the registered handler — and repaints the window. The server-owned PTY shows no `hqi`, which is the regression itself. Committing puts a non-ASCII character on that same PTY while the latin keys still never appear. Finally, switching to a passthrough engine and typing one key must add exactly one character: registering a handler makes GPUI follow an un-stopped `KeyDown` with `replace_text_in_range(key_char)`, so without the root listener's `stop_propagation` every printable character is typed twice.

Both PTY comparisons squeeze out spaces, because 我 is double-width and the snapshot reads its trailing spacer cell back as one. Phases poll rather than sleep: a commit still has to cross the IPC socket, reach the PTY, be echoed, and return as a screen update, and selecting an ibus engine is asynchronous — keys pressed while the switch is in flight are swallowed outright.

### Window sharing and control handoff

`tests/e2e/visual/share-control.sh` is the app-level oracle for the feature-015 share rows: it drives the real client against the real server and asserts both the pixels and the wire.

[[crates/scribe-server/src/ipc_server/tests/share_endings.rs]] interposes a takeover between authorization and close. The old writer must lose both close operations even if its sink is still present. When sharing starts during a host attach, the guest keeps its sink and the host reports a viewport.

Multi-machine sharing needs a second machine, so the run interposes  (`scribe-test share-tap`, enabled with `SCRIBE_SHARE_TAP=1`) between the client and `scribe-server`: the entrypoint renames the real socket to `server-upstream.sock` and the tap binds the original path, so the client's `Hello` handshake, its `SessionList`, and every byte of pane output still come from the real server over the real framed protocol. The tap records every frame in both directions to `/output/share-wire.jsonl` and injects the four notices a remote participant would have caused via  (`scribe-test share-inject`). The daemon connects before the tap is interposed, so the client under test is the injection target. The target is the connection that most recently sent `Hello` ([[crates/scribe-test/src/share_tap.rs#InjectTarget]]), not the newest one: a client also opens short-lived connections for one question each, and the connect picker's dial asks for this machine's device identity that way. When the target was simply the newest connection, that question took it, and every notice injected after a picker dial reached nobody.

The script walks the surface in five phases, screenshotting each: a `ShareRoster` raises the roster panel and the presence badge; a session-control inventory listing a phone puts the device span in the status bar; an inventory carrying that phone's request opens the modal prompt, swallows an ordinary keystroke, and Esc puts `SessionControlDecision { accept: false }` on the wire; an inventory without the request takes the prompt with it; and `ShareEnded` tears the roster down. The wire assertions read the recorded JSONL, so they prove the client emitted the frame rather than that a test constructed it.

Keystroke *suppression* is asserted from both the client log and an absent `KeyInput`. A fresh GPUI window now bootstraps a real first PTY, so the wire assertion is meaningful rather than vacuously true; `run_share_key` logs every swallowed key as the independent client-side oracle.

### Application titles own AI task-label fallbacks

`tests/e2e/visual/ai-task-label.sh` proves standard OSC 0/1/2 tab-title ownership while AI task labels remain a fallback source.

### AI indicator paints provider state

`tests/e2e/visual/ai-indicator.sh` checks tab and pane-border pixels from a real provider hook, then verifies a hot-reloaded processing color repaints both surfaces without another hook edge.

This proves the live hook-to-paint and config-to-paint paths documented in . The baseline waits for the first painted frame: against a blank one every later pixel reads as changed. The border band runs from the window's edge to just inside the pane card's hairline, where the outline is drawn.

Nothing is stubbed. The image ships `scribe-hook-helper`, so the script posts a real hook event to the real `scribe-server` (the hook channel's endpoint *is* the server socket, exported as `SCRIBE_RUNTIME_DIR` by the entrypoint), the server translates and broadcasts the notice through , and the running client's tab strip repaints. `--provider=claude_code` drives the provider-tagged pair and `--provider=codex_code` the legacy Codex pair, because the server splits Codex back out for backward compatibility — so all four wire variants are exercised against one window.

Phase 0 borrows `overlay-actions.sh`'s trick for handing the client a pane: the entrypoint's `$SESSION` belongs to the test daemon's window and is therefore hidden from the client's `ListSessions`, so the daemon is stopped and the client relaunched, after which it adopts the session through the normal attach path. `scribe-hook-helper` needs no daemon — it addresses the socket directly with the session id in its environment — so the hook channel outlives that teardown.

Each provider first runs a set/clear cycle, then OSC 0 proves native ownership over AI metadata. The title-source phase drives OSC 2 → OSC 1 → newer hidden OSC 2 → empty OSC 1, followed by OSC 0 and independent clears. BEL and ST both terminate real pane output, and a semicolon-bearing title protects payload joining. The 54 px chrome-only band stops before the blinking terminal cursor.

### Clipboard and OSC 52 bridge

`tests/e2e/visual/clipboard-osc52.sh` is the app-level oracle for : the two-hop OSC 52 bridge, copy-on-select, the confirmation modal, and the copy / paste chords, none of which a headless test can show.

It runs through the recording wire tap ( with `SCRIBE_SHARE_TAP=1`, described under ) with `terminal.clipboard.{read,write}_mode = "prompt"` and a 1 ms burst window seeded through `SCRIBE_EXTRA_CONFIG`, so each phase raises its own modal instead of inheriting the previous decision. Phase 0 relaunches the client after stopping the test daemon, which both hands it the harness session and makes it the window's only participant — the server routes an OSC 52 prompt to the window's *controller*, so a client sharing the window with the daemon might never see one.

The OSC 52 phases drive the escape from inside the real pane (`printf '\033]52;c;<base64>\a'` typed through XTEST), because only a PTY-side emission reaches the server's policy engine. Each asserts three things: the client raised a modal, the answer left as a `ClipboardPromptResponse` frame on the wire, and the effect landed — the allowed write shows up in `xclip -o -selection clipboard`, and the allowed read comes back as a `ClipboardBridgeReadReply` whose `Ok` payload carries what was on the host clipboard.

The copy phase drags a real mouse selection across the pane and first requires release to place the selected needle on the X11 clipboard. It then reseeds the clipboard, presses the `copy` chord, and requires the needle again, distinguishing copy-on-select from chord wiring. The paste phase seeds the clipboard, presses the `paste` chord, and asserts the pasted text leaves as one `PasteInput` frame on the wire and that the shell's echo repaints the grid.

### Terminal viewport navigation

`tests/e2e/visual/terminal-viewport.sh` is the app-level oracle for scrollback paging, jump control, vi / copy mode, split-scroll, and the smart-selection context menu.

The jump-control pixel search includes the full lower-right control band above
the footer, while still requiring one 30px component before clicking its measured
center. Cropping the button itself must not turn a correct rendering into a failure.

Font scaling has its own stronger `tests/e2e/visual/terminal-zoom.sh` oracle, which also verifies published cell geometry on the wire.

It starts on the  with `terminal.scroll_pin = false`, so the plain terminal path cannot borrow the AI pin gate. The split-scroll phase hot-reloads the opt-in before posting its provider event. Every phase asserts a log line the wired path alone writes *and* a pixel effect, because either alone is weak: a log line does not prove the frame changed, and a screenshot diff does not prove which code produced it.

`shift+PageUp` must produce a `terminal scrollback moved` line with a non-zero offset and repaint the whole viewport — the second half is what would have caught the original defect, where the snapshot read the live screen and ignored the display offset entirely, so scrolling logged fine and changed nothing on screen. One click on the plain pane's bottom-right control uses the real 24px status-bar boundary, must log its local route and report offset 0, then a second click there must be inert. `shift+End` must report offset 0 again. `ctrl+-` must step the zoom level to `-1` and rescale the grid; `ctrl+0` must return it to `0`.

The vi-mode phase asserts three things, because the mode is only correct if all three hold: `ctrl+shift+space` logs `active=true`, three `k` presses add the hollow cursor box to the frame, and the daemon's own screen snapshot contains no `kkk` — a copy mode that leaks its motions into the shell is worse than no copy mode. `Escape` must log `active=false`.

Split-scroll needs both halves of its gate, so the phase posts a real `state_changed` event through `scribe-hook-helper` to make the client believe the pane is a Claude Code session, then pages up and requires the reported `pin_rows` to be non-zero. Finally a right-click over a viewport filled with URLs must log `smart selection matched` naming the `URI` rule, which only the live context-menu path can write.

#### A selection in the split-scroll pin is painted on its own row

`tests/e2e/visual/split-scroll-selection.sh` pins an AI pane's live tail with split-scroll, double-clicks a word on the last pinned row, and requires the highlight to be painted on that row.

With the pin up, the bottom rows show live lines while the rows above show history, so a painted row and the grid line on it no longer differ by one offset. The selection model holds the right line either way, which is why only pixels show the defect: before the viewport map the highlight was painted several rows away from the click, or not at all. The script turns `terminal.scroll_pin` on by hot reload, marks the shared session as an AI pane through the hook helper, and scrolls back until the client logs a non-zero `pin_rows`.

It then finds the lowest text row in the grid, double-clicks 30 px into it, and diffs the capture before and after. Everything that changed in the left of the grid must fit in one text row (at most 40 px tall) and contain the clicked point. It runs on the shared-pane rig through the generic `just e2e-visual`.

#### A selection drag ends wherever the button is released

`tests/e2e/visual/selection-release.sh` drags a selection, releases the button somewhere the grid band's own listeners do not hear it, and requires a bare pointer move afterwards to leave the grid unchanged.

A headless test calls the release handler directly and cannot show which listener a real release reaches, so this is driven with a real pointer through XTEST. Each phase captures the grid after the release and again after moving the pointer, no button held, to a far part of the pane. An ended selection changes at most hover chrome (a few hundred pixels at most); one still armed repaints every row in between (about 391,000 pixels before the fix).

Phase 2 releases over the open find box, a child of the grid band that stops the event; that is the case the window-level release listener fixed. Phase 3 releases over the status bar, outside the band, which failed on the audit base and was fixed one step earlier. It runs on the shared-pane rig through the generic `just e2e-visual`.

### The wheel scrolls and mouse reports reach the PTY

`tests/e2e/visual/mouse-reporting.sh` is the app-level oracle for : the wheel over the terminal grid, and the X10 / SGR-1006 reports a mouse-tracking application receives.

Both halves were invisible to every headless test. The crate contained no scroll-wheel handling at all, and `mouse_reporting.rs` was an unwired module with a green golden-byte suite — a suite that cannot tell a wired encoder from an unwired one, which is exactly how the pair survived to the launch gate. The run therefore uses the  plus the  wire tap (`SCRIBE_SHARE_TAP=1`), and asserts against three independent oracles: the client's own log lines, the recorded `KeyInput` bytes, and the pane's own screen.

The third oracle is what makes the run end-to-end. Each tracking phase starts a real `cat -v` in the pane behind the DEC modes under test and a non-canonical, non-echoing line discipline, so every byte the client forwards is printed straight back onto the pane as visible text (`^ plus the  wire tap (`SCRIBE_SHARE_TAP=1`), and every phase needs a screenshot diff *and* a recorded`Resize` before it passes.

Phase 10 covers default-on focus-follows-mouse. One button-free crossing must
add exactly one `focused pane moved` line and zero `KeyInput` frames. Motion
inside the same pane, over chrome, outside the window, and across a split with
the button held must add none; the first free move after release focuses once.

Phase 11 rewrites `terminal.focus_follows_mouse = false` under the running
client and waits for its watcher. Hover then stays inert, wheels in opposite
corners still name different sessions, and a normal click still focuses. This
pins the opt-out, live reload, pointer-relative wheel, and unchanged click path
in one state transition.

Phase 12 hands OS activation to `xmessage`, then moves across Scribe's panes.
Internal pane focus must change while `_NET_ACTIVE_WINDOW` stays on `xmessage`;
the wheel must still move the pointed-at pane without raising Scribe. Phase 13
holds a scrollbar press while crossing the split and requires focus to stay
put until the first button-free move after release; the press must scroll the
pane, which is what shows it reached the scrollbar.

`ctrl+-` must log `level=-1`, repaint the grid, and publish a smaller cell box with *more* columns; two `ctrl+=` presses must reach `level=1` with a bigger cell box and fewer columns than both the zoomed-out grid and the baseline. The column assertions are the point: a client that rescales glyphs inside a frozen `cols`x`rows` box also repaints and also emits a `Resize`, so pixels and frame counts alone cannot tell a real zoom from a cosmetic one. `ctrl+0` must return `level=0`, republish the pre-zoom geometry field for field, and leave a frame within a few hundred pixels of the pre-zoom capture — the seeded rows are short enough that no zoom level wraps them, so a restored grid is a restored image.

### A live window resize republishes every pane

`tests/e2e/visual/window-resize.sh` is the app-level oracle for a window-manager resize: the geometry has to reach the server and the PTY, and the pane has to keep showing the server's own screen throughout a stepped drag.

Nothing headless could have caught the defect it covers. The cell arithmetic was always right; what was missing was the *frame* that observes the new grid band, because the band's rect is written during prepaint and the one repaint a bounds change buys still reads the previous rect. So the client re-laid its panes on screen while every PTY kept its pre-resize size — visible only as an application wrapping at the old column count. The run therefore uses the  plus the  wire tap (`SCRIBE_SHARE_TAP=1`).

Each resize phase needs three independent things before it passes: a screenshot that differs from the previous shape by thousands of pixels, a recorded `Resize` whose `cols`x`rows` moved in the right direction (up when the window grows to 1700x1000, back down when it shrinks to 900x600), and `stty size` inside the pane reporting exactly those cell counts. The last one is the end-to-end oracle — the kernel's window size is set by the server, so a client that only wrote a frame to a socket cannot satisfy it.

A fourth phase watches an idle window for several seconds and requires *zero* further `Resize` frames. The republish is scheduled from the measuring write, so a gate that fired on every frame rather than on a moved rect would turn a redraw into a `Resize` storm; that regression looks identical to a correct fix in every other assertion here.

Every assertion above is about geometry, and geometry is not integrity: a pane can publish the right cell counts, drive the PTY to them and repaint tens of thousands of pixels while showing nothing at all. A whole-pane rebuild is state rather than a delta — it paints every row as exactly `cols` characters and ends on an absolute CUP — so replaying one into a grid of a different shape autowraps the entire screen into scrollback and leaves the viewport blank. Three further phases close that hole, and they are the only assertions in the file that would have failed on the pre-fix client.

They seed five marker commands whose "command not found" line is 125 columns wide, then compare the window against `scribe-test snapshot` row for row. The server's snapshot is the oracle for what should be on screen; the window is read back as per-row ink from an `import -window` crop of the grid band, so every row the server calls non-empty has to carry ink at the same row index and at most a slack of two rows may carry ink the server does not have. Phase 5 runs the comparison with **no** resize at all, which is what separates a rest-state corruption from a resize defect. Phase 6 drags the window narrow in eight `xdotool windowsize` steps — a drag's cadence, so each configure event lands while the previous round trip is still in flight — and requires both that the reflow onto two rows per marker reached the screen and that no row was lost. Phase 7 drags back out, replaying rebuilds *wider* than the grid the client is leaving, which wraps in the opposite direction.

The seed length is what makes the comparison sharp. At 178 columns each marker occupies one row and at 107 it occupies two, so a client still painting the shape a rebuild was rendered at keeps the old row profile and fails even though its published `cols`x`rows`, its `stty size` and its pixel diff are all perfect. No keyboard input is sent during any content phase, so nothing but the resize pipeline can be repairing the screen. The row arithmetic mirrors the configured default tab and status bands plus the 1.35 line-height ratio at font size 14, with each band inset by 3 px so the focused pane's 2 px accent border is never mistaken for text.

### Prompt marks and mark-relative jumps

`tests/e2e/visual/prompt-marks.sh` is the app-level oracle for : OSC 133 ingestion, the three mark-relative jumps, and a preserved viewed anchor across suppressed AI ED 3.

It runs on the  so a real shell writes real OSC 133 bytes into the very pane the window renders — the server's OSC interceptor and its `PromptMark` emission are therefore on trial alongside the client. Three commands are recorded with the middle one exiting non-zero, and each block's filler rows carry a bar that grows at a per-block rate, so two viewports parked on different marks are visibly different frames rather than near-identical walls of text.

The expected landing rows are read back out of the client's own `prompt mark recorded` lines rather than hard-coded, which keeps the assertions independent of how many rows the window happens to have. Pressing `ctrl+shift+b` before any mark exists must log `prompt jump found no mark` and leave the frame alone (FR-011) — a different observation from the chord being swallowed, which produces no line at all. `ctrl+shift+z` twice must walk to two successively older marks, `ctrl+shift+x` must land back on the first of them, and `ctrl+shift+b` must land on the *middle* command's row, which separates the wired behaviour from both the newest mark (what a plain jump-up reaches) and the oldest.

The final phase starts on the failed command's viewed anchor, arms the pane as an AI session, and emits a real ED 3. The server must filter the sequence without emitting `ScrollBottom`; the before/after frames stay below the full-viewport difference threshold. A later `scroll_bottom` chord must report `moved=true offset=0`, proving the user still had a view to leave before choosing the live tail.

### The command-mark scrollbar paints its thumb and ticks

`tests/e2e/visual/scrollbar.sh` is the app-level oracle for : the overlay thumb, its success/failure command ticks, the shift a scrollback trim causes, and the idle fade.

None of that reached a pixel before, because `scrollbar.rs` shipped with a green unit suite and no caller at all.

Every assertion is made in a 24 px strip cropped from the pane's right edge, which is the only region the overlay writes into. It runs on the  so a real shell writes the OSC 133 bytes into the very pane being measured, and the filler rows are kept short so no glyph ever reaches the strip.

Hover is what makes the run deterministic instead of a race: parking the pointer in the hit zone pins the overlay fully opaque and clears the idle timer, so the strip can be captured and compared without the 1.5 s delay expiring between screenshots. The control is a rested capture taken twice with the pointer parked away from the edge; it must be byte-identical to itself, or a later "the thumb painted" diff would prove nothing.

The ticks are asserted by hue rather than by position: a pixel counts as a success tick when its green channel leads the other two, and as a failure tick when its red does. A strip holding both is what separates a wired paint path from one that renders neutral marks, because it also requires the OSC 133 `A` → `D` exit codes to have been resolved.

The trim phase drives the server's real AI path — arm the pane with `ScribeAiLaunch`, emit an ED 3 to set the preserved-scrollback baseline, grow the history with plain output, then emit a second ED 3. The filler between the two carries no OSC 133 deliberately: a `PromptStart` tells the server the AI tool exited, which clears the provider and the baseline with it, and the second ED 3 would never be filtered. The trim is then asserted twice over — the client logs the rows its own grid dropped and how many marks survived, and the topmost success tick has to sit on a different row than before.

### Subscribe and snapshot session tooling

`tests/e2e/visual/session-tooling.sh` is the app-level oracle for the `Subscribe` and `RequestSnapshot` parity rows: it drives the real client against the real server and asserts both frames on the wire at the lifecycle points that produce them.

Neither message could be proven by a headless test, because the gap was reachability — the frames existed in the frozen protocol and nowhere in the client. The run therefore reuses the  wire tap (`SCRIBE_SHARE_TAP=1`) purely as a recorder, truncating `/output/share-wire.jsonl` at each phase boundary so a frame found afterwards can only have come from the action that phase performed. Phase 0 is the same daemon-stop-and-relaunch preamble as `overlay-actions.sh`, which is what puts the client on the `ListSessions` →  path.

The `Subscribe` half asserts a client frame naming the attached session, that its record line follows the `AttachSessions` that authorises it, and that `scribe-server` logged no `Subscribe denied for unattached session`. The `RequestSnapshot` half types a marker into the pane, edits `appearance.font_size` under the running window so  fires, then asserts the request follows its `Resize`, that the server answered behind it with a `SessionReplay` whose decoded text (`scribe-test replay decode`) contains the marker, and that the client logged `repainted pane from server replay` with the same `cols`/`rows` the recorded frame carried — tying the repaint to that exact reply rather than to some other snapshot.

#### SessionReplay resize resync preserves scrollback

The session-tooling run fills history and pages up before a font-size reload drives a `SessionReplay`. That resync must leave the viewport scrolled.

A following `shift+End` must move to offset zero, which rules out a resync that silently returned the pane to the live bottom.

### Terminal bell attention routing

`tests/e2e/visual/bell.sh` is the app-level oracle for the `Bell` parity row: it drives a real BEL byte out of a real shell and asserts what the running client does with it (see ).

The module's own `#[gpui::test]`s were green the whole time the client did nothing with a bell, because the gap was reachability — `bell.rs` was outside `main.rs`'s import closure and every `ServerMessage::Bell` fell into the reader's catch-all. Nothing here is forged: `SCRIBE_SHARED_PANE=1` puts the client in the daemon's window, so `scribe-test send` runs `printf "\a"` in the very pane on screen, the server's `Term` turns the BEL into a `MetadataEvent::Bell`, and the server broadcasts it.

The routed behaviour is asserted as a window property rather than as pixels. `Window::request_attention` sets the `WM_HINTS` urgency flag on X11, and `xprop` prints its urgency line only when the flag is set, so the presence of that line is the assertion and its absence is the suppressed case — which is why the image installs `x11-utils`. Three phases separate ingestion from routing: a bell to the focused foreground pane must log `terminal bell received` and yet leave no urgency flag and no `terminal bell requested window attention`; the same bell with the window iconified must produce both; and refocusing must make the pane silent again, which is what proves the middle phase was the gate opening rather than the routing merely having warmed up.

### LAN approval and mutual-TLS dial

`tests/e2e/visual/lan-approval.sh` is the app-level oracle for the eleven feature-014 LAN rows: it drives the real client against the real server and asserts both the pixels and two separate wires.

 passed its headless suite for months while `lan_approval.rs` was outside `main.rs`'s import closure, which is exactly the failure mode this script exists to catch — so every assertion is either a frame recorded leaving the real client or a pixel change in the real window.

Two rigs stand in for what one machine cannot supply, and neither fakes the client or the protocol. The  wire tap (`SCRIBE_SHARE_TAP=1`) relays the Unix socket, recording every frame in both directions; `LanApprovalRequest` is injected through it because the owning server only pushes one for a real unknown device.  (`scribe-test lan-peer`) stands in for the second machine's LAN listener: it borrows this machine's own device identity over `GetLanDialIdentity` and terminates a REAL mutual-TLS handshake with the same `LanTls` builder the shipped listener uses, so the `LanHello` it records is the one the client actually put on the encrypted wire. `SCRIBE_KEYRING=1` starts a session D-Bus and an unlocked gnome-keyring in the entrypoint, because the LAN device key is keyring-sealed and `scribe-server` fails closed without one — every other visual test keeps the lighter, keyring-free container.

Four phases run after the same daemon-stop-and-relaunch preamble  documents. The startup probe's `GetLanEnv` and `ListLanPeers` are asserted on the wire together with the real server's `LanEnv` and `LanPeerList` answers and the client's own log lines proving it acted on them — no injection is involved, and the peer list is legitimately empty in a container with no mDNS. An injected `LanApprovalRequest` must then change the window's body pixels, and a bare Enter on the default focus must put `LanApprovalDecision { approve: false }` on the wire; a second request with `name_collision` set, Tab, and Enter must put `approve: true` on it. Finally a client launched with `SCRIBE_LAN_DIAL` must fetch its dial identity from the real server, land a `LanHello` on the stand-in peer's encrypted wire, show "Waiting for approval on the peer…" while the peer holds the gate, and send `Hello` over the LAN link once the gate approves.

The approving frame is also the modal focus-trap oracle: exactly one Tab must move from Decline to Approve. If global titlebar traversal claims that Tab, Enter cannot emit the approving `LanApprovalDecision` and the phase fails on the recorded wire.

Phase 1's baselines are sampled before the relaunch, because the LAN probe runs as part of connecting; sampling afterwards would race the frames the phase waits for. The dial phase skips loudly rather than passing silently when the stand-in cannot borrow an identity, so a container without a keyring reports a gap instead of a green run.

### Tailnet remote control

`tests/e2e/visual/remote-control.sh` is the app-level oracle for the feature-013 tailnet rows: it drives the real client against the real server and asserts both the pixels and two separate wires.

Desktop transport regressions run without a live peer. [[crates/scribe-server/src/ipc_server/tests/session_observer.rs#desktop_tls_delivers_the_last_frame_after_backpressure_without_another_write]] sends a single 32 KiB frame across a 4 KiB mutual-TLS pipe. The tests for [[crates/scribe-common/src/framing.rs#write_server_message]] exercise old array readers, binary negotiation and exact payload round trips.

[[crates/scribe-server/src/ipc_server/tests/remote_pty.rs]] stalls one input writer while another pane and a window-list probe advance. The tests check paste ordering, displacement, generation invalidation, cancellation and the connection limit on queued input. The overflow test for [[crates/scribe-server/src/ipc_server.rs#repair_session]] holds the terminal lock, injects a final echo before snapshot capture and checks that the stalled viewer receives the replacement followed by the echo. The healthy viewer of the same session gets only the echo.

[[crates/scribe-server/src/ipc_server/tests/local_input.rs]] runs the same loop as a local window. A pane whose program never reads its input is pasted more than its PTY holds, and the same connection must still type into another pane, resize the stuck one and close it, discarding its queued input. The other tests pin the local rules: a full lane loses the excess without a disconnect, a client that hangs up is still heard without waiting on a stuck pane, and an interrupt discards the typing queued behind a blocked write only when the terminal's own modes would flush for it: in the default mode it does, keeping a queued focus report and any earlier interrupt; in raw mode or with `NOFLSH` nothing is discarded; rebound interrupts and literal-next characters may be printable; a trailing literal-next in a multi-byte key (including Alt+Ctrl+V) survives an empty key, paired quotes cancel, and Ctrl+V quotes nothing without `IEXTEN`; conflicting signal/quote bindings and uncertain paste endings do not cause a speculative flush; a later interrupt preserves the full quote chain of a started write but discards a pair still waiting together; and a lane that is refusing input still takes an interrupt, a quoted one included, after which the next clears it. A paste that carries end markers, nested ones and U+009B too, cannot close its own brackets, and without brackets it arrives as it was sent. Two more hold a lock a lane job is in line for and require that the connection still ends when its output fails mid-request, and that admitting the next input does not wait behind a job nobody is running.

[[crates/scribe-server/src/ipc_server/tests/reader_replies.rs]] holds a session's PTY writer the way a parked paste does, has the program ask for device attributes and keep printing, and requires that the later output still reaches the window and that the answer is delivered once the writer is free. Three more park a reader that owes an answer: it acknowledges without waiting on the program and without keeping a place in line for the PTY writer, writes nothing while parked, delivers the answer after a failed handoff and never after a committed one, a reader the handoff gave up on queues its answer without writing it, and one given up on in the middle of its settle, with the clock frozen to hold it there, does not write an answer the PTY would take at that instant. The queue's own tests in [[crates/scribe-server/src/ipc_server/pty_replies.rs]] cover ordering, the drop of the newest answers when full, an OSC 52 answer emptied by a control change while it queued, and a held answer of either kind giving up the PTY writer and being decided again on the retry.

[[crates/scribe-server/src/ipc_server/tests/reader_panic.rs]] starts a restored session whose event channel the test keeps, sends the reader a reply formatter that panics, and requires the ordinary exit: `SessionExited` published, the registry entry and attachment gone, and the reader task ended by returning.

 and  passed their headless suites for months while both modules sat outside `main.rs`'s import closure, which is exactly the failure mode this script exists to catch — so every assertion is either a frame recorded leaving the real client or a pixel change in the real window.

Two rigs stand in for what one machine cannot supply. The  wire tap (`SCRIBE_SHARE_TAP=1`) relays the Unix socket, recording every frame in both directions; `WindowTakenOver`, `RemoteDisconnect` and the viewer `ShareRoster` are injected through it because the owning server only produces them for a real second machine.  `scribe-test lan-peer` stands in for the second machine's listener, the same stand-in the LAN script uses, because a machine dialed at its Tailscale address is reached exactly as one on the local network is: it terminates real mutual TLS with an identity borrowed from the real server (which is why the recipe starts a session keyring), refuses any first frame but `LanHello`, answers the approval gate, and splices an approved connection directly to the tap's upstream server socket so the GPUI client remains the tap's injection target. Until 2026-12-19 a separate `remote-peer` stood in for a plain-TCP listener that asked Tailscale's WhoIs who was calling; it went with that rule.

Six phases run after the same daemon-stop-and-relaunch preamble  documents. The startup probe's `GetRemoteEnv` and `ListRemotePeers` are asserted on the wire together with the real server's `RemoteEnv` and `RemotePeerList` answers — no injection is involved, and a container with no tailnet legitimately produces the fail-closed `tailscale_detected = false` and an empty peer list, which is precisely why the phase asserts the client's own log lines rather than the payloads. The next phase opens the command-palette picker in the real window, injects one discovered peer, screenshots its visible row, proves Enter sends `LanHello`, `ListWindows`, and receives `WindowList` over the stand-in's mutual TLS, then dismisses both picker stages before later palette input. An injected `WindowTakenOver` must then change the window's body pixels, a plain letter must add no `KeyInput` to the wire while the window is frozen, and Enter must redial, putting a `Hello` with `takeover = true` for the same window on the wire, and repaint. An injected `RemoteDisconnect` must surface its typed reason. With the client seated as a guest, "New Tab" must send `CreateSession` directly. "Close Tab" must send `DispatchAction` to the owner and receive `ActionDispatched`. An injected `RunAction` must open a real tab. Finally a client launched with `SCRIBE_REMOTE_DIAL` must log that it dialed by the Tailscale route, land a real `LanHello` on the stand-in peer over mutual TLS, accept its approval, and send `Hello` over the link.

The picker test compares the visible window rows before and after Down. The attached client must name its destination in the native window title. Escape cancels the remote close dialog; confirming Disconnect must exit without a `CloseWindow`, `CloseSession` or `QuitAll` frame reaching the peer.

The stand-in runs on loopback. It verifies the desktop handshake, routing and disconnect behavior, not latency through a Tailscale relay. To check a reported freeze, correlate client probe failures with host attach and disconnect times. Measure key-to-paint on the connecting desktop during a multi-pane restore and during sustained output in another pane. [[crates/scribe-common/src/perf_probe.rs#record_pty_output]] ends the echo measurement at receipt, before the pane is painted.

Phase 1's baselines are sampled before the relaunch, for the same reason the LAN script's are: the remote probe runs as part of connecting. The suppressed-keystroke assertion is a *count* on the recorded wire rather than a screenshot, because "nothing happened" is exactly what a screenshot cannot distinguish from an idle pane.

### Older windows against a newer server

[[crates/scribe-common/src/protocol.rs#LegacyLogin]] is held by decoding today's frames into the shapes a window built before protocol 14 has: a participant, a controller and a takeover must each still carry a login name it can read.

The shapes are written out in the test, because the point is a binary that no longer exists in the tree. A companion test reads a takeover from an older server, which names an account, and one with no such field, as the visual scripts inject. Removing the field outright passed every suite, since each builds client and server together; it showed only when the dev server was upgraded under windows that were already running.

### Settings trust and preflight controls

`tests/e2e/visual/settings-trust.sh` is the app-level oracle for the redesigned settings window's grouped navigation, search, trust rows, and env preflight: it drives the real window against the real server and asserts each frame on the wire.

A green unit test over  cannot show anything here — every one of those helpers passed its parser tests while having no caller at all. The run therefore starts the container with `SCRIBE_VISUAL_APP=settings`, which launches `scribe-client --settings` instead of the terminal window, plus `SCRIBE_SHARE_TAP=1`. The tap is mandatory rather than optional: the settings window never registers a client connection, so its one-shot transient sockets are observable only in the tap's `/output/share-wire.jsonl` record.

`SCRIBE_SEED_TRUST=1` plants one trusted network and one approved device into the server's `lan_trusted_networks.toml` / `lan_trusted_devices.toml` before it starts, because a single container has no second machine to approve and no fingerprintable Wi-Fi to trust — without the seed the Remove and Revoke rows would never exist to reach. The documents use the real on-disk shape, whose `version` and `owner` fields the server validates on load.

`SCRIBE_SEED_LAN_IFACE=1` covers the other half: every harness container runs with `--network none`, so its network namespace holds nothing but `lo` and [[crates/scribe-server/src/lan/network.rs#current_network_fingerprint]] correctly fails closed with no default route at all. The settings window then rightly hides the addable-only "Trust it" row, every focus offset after it shifts by one, and four Down presses land past Revoke. Rather than stub the gate or give it a test-only override — scaffolding that could become a production bypass of a defense-in-depth activation gate — the entrypoint makes the namespace truthful: a veth pair, an address, a default route, and a permanent gateway neighbour, so the REAL `netdev` route and neighbour read production performs succeeds on its own. `veth` is used over `dummy` because Docker's bridge networking keeps that module loaded, and both ends stay in this namespace attached to nothing. It needs `--cap-add NET_ADMIN`, which is namespaced: the host's routing, NAT, and iptables state is untouched and `--network none` still holds. The seeded gateway MAC and subnet deliberately differ from the seeded trusted network's, because "Trust it" exists only while the current network is addable AND not already trusted; the script asserts the neighbour entry as a precondition before its first `GetLanEnv`.

The script walks nine phases, screenshotting each: the sidebar focus seed is proved inert (nothing on the wire); keyboard-traversing the whole grouped nav to Remote puts `GetLanEnv`, `ListTrustedNetworks`, and `ListTrustedDevices` on the wire and renders both list replies; a Ctrl+K search for `remote` narrows the nav to that one page and its Refresh control re-issues the queries; a search for `android` still reaches the Remote page, and the phone app's Copy link, the last runtime target while both seeded rows precede it, leaves the Android download link on the X clipboard and adds no frame, and the wheel scrolls the QR code into the screenshot because focus does not scroll the page; the seeded device's Revoke adds exactly one `RevokeTrustedDevice` frame and that frame carries the seeded device id; the seeded network's Remove sends `RemoveTrustedNetwork` carrying that record id and both lists re-render as empty; "Trust it" sends `AddCurrentNetworkTrusted` (last of the remote-page phases, because a fingerprintable network would add a row and no later phase may depend on the list length); a search for `keystore` reaches the environment page's action, which sends `EnvPreflight` and gets an `EnvPreflightResult` back; and a search for `persist environment` flips that toggle ON, which runs the same gate before committing.

Every control is reached through a semantic target rather than a coordinate: the search field via its own Ctrl+K shortcut, and each control via the traversal order of [[crates/scribe-client/src/settings/window.rs#SettingsWindow#focus_targets]] — visible nav pages, then the Remote page's live trust actions, then the selected page's actionable controls. A phase therefore says "the second focus target while the search reads `remote`", so grouped nav, the 1040x720 minimum geometry, the custom client chrome, and the search bar can all be re-laid-out without touching the script, and no production layout constant exists to keep a click landing on a row. The device is revoked before the network is removed because device rows follow network rows in that order, and each phase re-seeds its origin first.

The single click is that seed, in the middle of the sidebar's 36px version footer; the only other pointer use is the wheel that scrolls the phone app into its screenshot. It exists because nothing holds the GPUI focus handle when the window opens, so the first keystroke would otherwise dispatch to the window root and be dropped; the click hands the root its handle and resets `focus_index` to 0 through `clear_keyboard_navigation`, which is why every phase can count Down presses from a known origin. Phase 0 asserts it sends no frame, so a future sidebar that puts a control there fails loudly instead of silently mutating config.

The footer is the one part of the sidebar that cannot become a control by accident: a `flex_none` `Role::Note` pinned below the nav list, which is its own scroll region, so adding pages scrolls them rather than pushing anything into the seed point. Aiming at the empty background below the last nav item is what the grouped-nav redesign broke — the list grew under the old point and the seed click started selecting Remote, putting four frames on a wire phase 0 requires to stay silent. The point is window-relative (`xdotool mousemove --window`) because under a reparenting WM `getwindowgeometry`'s absolute Y carries the frame offset and absolute arithmetic aims low.

### A maximized window survives an update

`tests/e2e/visual/maximized-restore.sh` (`just e2e-visual-maximized-restore`) drives the restore path an *update* takes, which is not the one a quit takes.

A package upgrade first hot-handoffs the server while the old client reconnects, then stops that client with SIGTERM (`stop_client_processes` in `dist/debian/postinst`) and launches its replacement. The test opens two UI windows, maximizes the newly opened sibling, uses `scribe-test server upgrade` for the real fd handoff, terminates the client, and relaunches against the handed-off sessions.

The oracle is the complete visible-XID set plus `_NET_WM_STATE`, because screen-sized is not the same state and newest/lowest XID does not identify a logical window across processes. Both replacements must appear and report their restored app frames, exactly one must then hold both maximize atoms, and the screenshot plus a second set-wide read prove neither a late GPUI toggle nor a delayed fan-out changed that invariant. The harness daemon's unrelated session is closed before handoff so only the two UI windows participate.

The script maximizes through an EWMH ADD client message because the image's xdotool predates `windowstate` and `wmctrl` is absent. [[client#Client#GPUI Client Spike#Restored Window Placement]] explains why X11 creation suppresses GPUI's independent toggle and leaves Scribe's ADD as the sole state transition.

### Ctrl+click links open for real

`tests/e2e/visual/terminal-links.sh` (`just e2e-visual-terminal-links`) is the app-level oracle for [[client#Client#URL Detection#Ctrl+Click in the GPUI Client]] and failed-link feedback. Detection is unit-tested against a grid; this drives the live pointer, pane, and opener path.

A fixed URL column covers the visual pane midpoint without glyph measurements. The disposable container's `xdg-open` shim records real spawn arguments and can be rewritten to succeed, fail, delay, or disappear; the client resolves it at each spawn, so no relaunch is needed. The original phases retain the modifier gate, Ctrl underline, URL activation, OSC 7-relative path resolution, dot-prefixed path, and original-repro assertions.

`link-fail-notfound` removes every `xdg-open` reachable through the client's PATH, then requires the resulting Ctrl-click to paint feedback without invoking an opener. `link-fail-dismiss-key`, `-click`, `-wheel`, and `-output` compare the annotation rectangle with its original pixels after each dismissal; the key, button report, and wheel report cases also require their trigger to reach the PTY. `link-open-success-silent` records a successful child with no paint delta, while `link-fail-stale-drop` changes pane output before a delayed failure reports and requires the settled frame to remain unchanged.

`hover-preview` emits an OSC 8 fixture, then requires both its foreground underline and the changed left status-bar crop; `hover-unhover-restore` requires the ordinary left group to return byte-for-pixel. The final Ctrl+Shift+U cycle captures default, busy-row, clamped, and top-flip annotation states through the same renderer as failed Ctrl-clicks.

### Window lifecycle over the wire

`tests/e2e/visual/window-lifecycle.sh` is the app-level oracle for the seven window-lifecycle parity rows: it drives the real client against the real server and reads every frame off the recorded wire (see ).

Nothing is stubbed and nothing is injected. The wire tap (, `SCRIBE_SHARE_TAP=1`) is interposed purely as a recorder, so every server frame the script asserts on is one the real `scribe-server` chose to send in answer to something the real client sent. `tests/e2e/visual/window-lifecycle-config.toml` is seeded through `SCRIBE_EXTRA_CONFIG` to turn `remote.enabled` on, because the window-list poll is gated on it exactly as the winit client gates it; the entrypoint writes that file after the server has already started, so only the client's poll is affected and no remote listener is bound.

The seven phases each assert a different half of the conversation. Phase 0 reads the client's own nonempty `FocusChanged.gained` to identify the shell fresh-window bootstrap placed in the visible pane; the separate session the entrypoint creates for `scribe-test` is deliberately ignored. Phase 1 waits for a `ListWindows` and its `WindowList` answer to both appear and for the client to log the reply's shape, so a dropped reply cannot pass. Phase 2 iconifies and re-activates the window and asserts the exact `FocusChanged { gained: null, lost: <session> }` and its mirror image, then creates a second tab and asserts a report that names a gain *and* a loss. Phase 3 exits that tab and proves the process stays alive without sending `CloseWindow`, then exits the remaining terminal and requires `CloseWindow`, `WindowClosed`, and process death in order. Phase 4 sends WM_DELETE_WINDOW through openbox's Alt+F4 (`xdotool windowclose` is deliberately not used — it calls `XDestroyWindow` and bypasses the protocol), asserts the client vetoed the close and painted its dialog instead of dying, and then that "Quit Scribe" put `QuitAll` on the wire, that the server broadcast `QuitRequested`, and that the process exited on it. Phase 5 relaunches, opens a *second* window with Ctrl+Shift+N, proves the original repairs a missed activation during Claude's focus-mode restore, then asserts "Kill Window" on the focused sibling sent `CloseWindow` naming that window's id, that the server answered `WindowClosed`, and that only that window's frame went away. Phase 6 kills the survivor and requires the process to exit on the ack.

The second window in phase 5 is the phase. One client process hosts every window, so a kill that ends the *process* is invisible with one window open and takes every sibling down with it as soon as there are two — and merely closes them, since nobody asked the server to destroy their sessions. The assertions are therefore all on the sibling: its X11 frame is still mapped, a `scribe-client` process is still alive, and no `CloseWindow` ever named its id. The frames are compared as sets of X11 window ids captured before and after the new window opened, so the phase names the victim and the survivor explicitly rather than trusting the newest-window heuristic `find_window` uses. Splitting the last window's kill into phase 6 keeps "the process exits when the last window goes" an assertion of its own, rather than a side effect nothing checks.

The one-Tab Quit Scribe path and two-Tab Kill Window path are focus-trap checks as well as action checks: traversal must remain inside the close modal until Enter emits the exact lifecycle frame, while the real server acknowledgement remains the only exit oracle.

Exiting is asserted as process death rather than as a screenshot, because the whole point of the acknowledgement is that the app goes away; a pixel check could not tell a torn-down window from a hung one.

#### Claude focus-mode restore repairs activation

The Docker visual probe requires EWMH reactivation to emit `FocusChanged.gained` and a second CSI focus-in after Claude Code 2.1.228 restores DECSET 1004.

The bounded raw-PTY stand-in reproduces Claude's exact alternate-screen suspend and restore order. It stops reading while blurred, requests the original XID, and restores immediately; the wire tap proves the client repaired its focus state, while the probe proves the server delivered the resulting `ESC[I` to the application.

### Window manager

`tests/e2e/visual/window-manager.sh` reaches every kind of row through the real palette and asserts each outcome on the wire or the X server. `just e2e-visual-window-manager` runs it.

Its headers declare the wire tap and seed no config ([[test#Test Harness#E2E Recipe Contract#Scripts declare their own rig]]). Remote control stays off so the run proves the [[client#GPUI Overlays#Window Manager|manager]] asks for the window list on its own. Phases 1 to 3 are real end to end. The harness daemon's window stands in for a window in another Scribe process, and phase 1 requires the `DispatchAction` naming it and the server's `ActionDispatched`. Stopping the daemon leaves that window with a running session and no client, and phase 2 requires a `Hello` claiming it with `join_window`, an `AttachSessions` for its session, and a second mapped window. Phase 3 raises the first window from the second and checks X11 activation.

A container has no second machine, so phases 4 and 5 inject the `WindowList` a remote-held window would produce. The injection follows a real poll so the next one cannot overwrite it, and the query is typed first to keep only the screenshot and Enter inside that interval. The shared window must be claimed with `takeover: false` and the exclusive one with `takeover: true`. No `KeyInput` may leave the client during the run.

### Remote-created windows open here

`tests/e2e/visual/remote-window-adopt.sh` proves the owning machine opens a window only another device has, without disturbing either user. `just e2e-visual-remote-window-adopt` runs it.

Its headers declare the wire tap and `remote-window-adopt-config.toml`, which turns remote control on and shares windows ([[test#Test Harness#E2E Recipe Contract#Scripts declare their own rig]]).

The harness daemon reports no workspace tree, and a window with one is attached through a different path, the one a real remote-created window takes. Setup therefore has a real client join the daemon's window once to report a tree, then replaces it with the plain client under test, which owns the singleton. Without that step the test passed against a build whose opened window still reported its size.

Only the `WindowList` reply naming a remote-only window is injected; the claim, the share, the attach and the snapshot are real ([[client#GPUI Overlays#Window Manager#Remote-created windows open here]]). Each window polls on its own clock and a real reply replaces an injected one, so the notice is repeated until the client logs the adoption. Phase 1 lets two real polls pass and requires that the harness daemon's window, which this machine already shows, is not claimed. Phase 2 requires exactly one join claim for a remote-only window, a second mapped window, and X11 activation back on the first.

Phase 3 minimizes both windows so nothing of Scribe's is active, then names the daemon's window, which holds a real session. The opened window joins the real share and keeps the focus the window manager gives it, yet typed keys produce no `KeyInput` and no `Resize` leaves for that session. Phase 4 requires a restore snapshot with a launch and an index entry for the window. Phase 5 clicks in it and requires the `Resize`, then a `KeyInput`, which also proves the earlier zero counts were not a matcher that could never match.

### Copies in a remote-created window

`tests/e2e/visual/remote-window-clipboard.sh` proves a program's copy lands on the clipboard of the machine the person typing is at. `just e2e-visual-remote-window-clipboard` runs it.

The rig is a real second desktop (`tests/e2e/visual/remote-desktop-common.bash`): another `scribe-client` with a home and an X display of its own, so its clipboard, windows and keyboard are its own. It dials the owning machine's LAN listener over the synthetic LAN the entrypoint seeds, goes through mutual TLS and is approved in the owning machine's prompt, and creates the window. The owning machine's client then opens that window by itself, from a real `WindowList`. The one thing the second desktop borrows is its device identity, which it asks "its own" local server for, and in one container that is the same server.

Phase 1 types an OSC 52 `printf` at the remote desktop: its clipboard gets the text, the owning machine's keeps what was seeded, and the wire tap, which records the owning machine's client only, holds no `ClipboardBridgeWrite` or prompt. Phase 2 clicks and types in the owning machine's view and requires the reverse, with exactly one recorded frame. Phase 3 goes back. Before the change to [[server#Sessions#Clipboard Gating#Who a request goes to]] phase 1 failed with the copy on the owning machine's clipboard.

### Remote desktops told of a closing

`tests/e2e/visual/remote-window-close.sh` proves what a remote desktop is told, and is left with, when the owning machine's view of a shared window goes away. `just e2e-visual-remote-window-close` runs it.

The rig is the second desktop of [[test#Test Harness#Visual E2E Tests#Copies in a remote-created window]], and a variable set in its shell tells the same shell from a new one. The outcomes are those of [[server#Remote Control#Sharing#When the owning machine's view goes]]. Phase 1 kills the owning machine's client: the remote is sent a roster, shows the notice, and goes on typing. Phase 2 starts that client again and requires its two restored windows and no third, one of them back in the remote's share. Phase 3 quits Scribe there: the remote is told the owner closed the window and then displaced, shows the banner, and a command run at it with Ctrl+J, which works before, does nothing then or after the reclaim; one Enter claims the window and finds the same shell. Phase 4 has the owning machine open the window again and kill it: the remote window stays up under its banner instead of vanishing, and one Enter closes it.

The notice and the banner are looked for where each is hung, as bright pixels in a band of the remote window that is bare ground otherwise. A comparison of whole screenshots would pass on a blinking cursor.

Before the change phase 1 failed: the remote was displaced from the window it had created.

### Client relaunch handling

The Docker visual relaunch cases cover singleton focus routing, cross-process restore-child recency, and stale-restore refusal against real GPUI windows and the server.

#### Plain relaunch focuses the live owner

A second plain client exits successfully before GPUI or server bootstrap, leaves server window and session counts unchanged, and activates the owner's most-recent terminal window.

#### Restore-child focus recency crosses processes

The visual case maps owner and restore-child PIDs to distinct X11 windows and proves focus routing without a network or wire tap.

`tests/e2e/visual/restore-child-focus-recency.sh` covers child and owner handoffs, stale-child fallback, duplicate suppression, timing bounds, and bare updater reclaim.

#### Refused stale claim stays fresh and non-destructive

A harness-bypassed singleton lets a plain bootstrap claim a live owner's persisted window. Server refusal yields one empty window without replay, duplicate sessions, child fan-out, or loss of the owner's restore index and snapshot files.

### Cold-restart restore drives the real client

`tests/e2e/visual/cold-restart.sh` (`just e2e-visual-cold-restart`) is the app-level oracle for spec 016's cold-restart restore and window geometry persistence rows. Every assertion is produced by the real `scribe-client` process (see ).

It exists because neither requirement can be shown headlessly and neither can be shown by the daemon stand-in  uses. The test therefore reproduces a crash literally: the client is `SIGKILL`ed and the disposable test server is then genuinely restarted, so both PTYs die with it and the relaunched client meets the empty `SessionList` that is the only condition under which a snapshot may be replayed. Server readiness is gated on the `scribe-server` process rather than on the socket file, because a stopped server leaves its socket behind and the replacement would otherwise be declared up while it was still losing the lock race.

The wire tap is deliberately not interposed — it renames the socket out from under `scribe-test server stop/start`, which this test has to perform. Assertions instead read both process logs: the client's for what it claimed, replayed and requested, and the server's for the PTYs it actually spawned in answer. Because the client logs with ANSI styling on, every numeric field is read through an escape-stripping filter; a raw `grep` would silently compare against a colour-coded value and pass on garbage.

Phase 0 hands the client a live pane through the same daemon-stop-and-relaunch trick  documents — CLOSING the entrypoint's client rather than killing it, because a killed client leaves its own login shell in a window the server keeps and the relaunch would rightly reopen that window too, leaving two windows and two snapshots for every assertion below to be ambiguous about — then splits it so the snapshot has a real pane tree, waiting for the split pane to actually adopt a session (an un-adopted pane is pruned from the snapshot). Phase 1 asserts exactly one window snapshot on disk carrying two `` plus a geometry record. Phase 2 resizes the window with `xdotool` and asserts the geometry record followed it, within a few pixels of WM frame slop. Phase 3 crashes the client and cold-restarts the server. Phase 4 asserts the relaunched client claimed the snapshot, replayed three panes across two regions, sent three restored `CreateSession` frames, and that the *server* answered with three brand-new PTYs. It also counts what reached the strip: three sessions are adopted but only **two** tabs are opened, because a tab owns its pane tree and the split's second pane is restored inside its tab rather than beside it. The launch-to-adoption pairing is therefore read off the adoption log rather than off the tab log, which no longer has one line per restored pane. Phase 5 asserts the window reopened at the persisted geometry, that every restored pane adopted a session, and that both panes asked for the same, less-than-full width — which is the pane tree surviving rather than one full-width pane coming back.

#### A restored region comes back on its active tab

`tests/e2e/visual/cold-restart-active-tab.sh` replays one region holding three tabs whose first was active, and requires the region to come back showing that tab with the keyboard on it.

The main script replays one tab per region, where the tab opened last is the only tab. Here every answer of the replay opens its tab on top of the previous one, so without the step that re-shows each region's recorded tab the region ends on its third tab. A cold restart leaves nothing on screen to read, so the first tab is marked by its working directory, which the snapshot carries and the restored shell starts in. Phase 1 requires that directory on the first tab's launch alone, next to `active_tab_index = 0`.

After the restart one command is typed into the window through XTEST. It writes its shell's directory to a file and fills its screen with a 24-bit colour. The file must name the first tab's directory (the keyboard is on the tab that was active, not the one restored last), and a screen capture must hold that colour (the tab with the keyboard is the one the region shows). It runs through the generic `just e2e-visual`; like the main script it restarts the real server, so it uses no wire tap.

### Layout restore drives the real client

`tests/e2e/visual/layout-restore.sh` (`just e2e-visual-layout-restore`) is the app-level oracle for the other half of a restart: the window comes back where it was, with its tabs in order and the right one selected.

The wire tap is mandatory, not incidental. The whole tab list exists only as a `ReportWorkspaceTree` frame — a screenshot shows the tab that is on screen and nothing about the ones that are not — so the test reads the newest report and asserts its leaf's `session_ids` and `active_tab_index` directly.

Phase 0 leaves one window with one adopted tab. Phase 1 opens two more and requires the report to name all three: naming only the visible pane is exactly the defect, and it passes every pixel check. Phase 2 selects tabs 1 and 2 and requires `active_tab_index` to follow (2 → 0 → 1) instead of the hardcoded 0. Phase 3 moves the window with `xdotool`, and phase 3b zooms the grid out twice and requires the debounced flush to write `zoom = -2` into the same record — two steps, because level -1 is also what a single stray chord would leave behind. Phase 4 restarts the client and requires the position, the tab order, the active tab, and the zoom level to all come back. The zoom half is asserted twice over: the record still reads -2, and one further zoom-out step reports level -3, which is only reachable from a live view that resumed at -2 — a window that came back unzoomed would report -1 and would then write that over the record. Phase 5 restarts a *second* time and requires the position to be unchanged again — a reparenting window manager positions its frame rather than the window, so an uncorrected restore walks the window down and right by one decoration every time, which a single restart hides and two do not.

### Geometry capture survives a resize

`tests/e2e/visual/geometry-capture-probe.sh` (`just e2e-visual-geometry-capture-probe`) resizes the window rather than only moving it, and asserts the record-to-window offset stays constant across that resize — a gap layout-restore cannot cover.

The offset in question is between the root-relative reading `xdotool` takes and what the capture path persists; whether it is zero matters far less than whether it is stable.

Layout-restore only ever moves the window, and a reparenting window manager answers a move with the synthetic, root-relative `ConfigureNotify` ICCCM requires — the one case that cannot expose a parent-relative reading. A resize instead earns a real `ConfigureNotify` whose `x`/`y` are relative to the WM frame, and GPUI's X11 backend stores that value verbatim without checking whether the event was synthetic (its `set_bounds` ignores the origin when the size changed, but a same-size event with a bogus origin is adopted whole). The hypothesis that this happens under the openbox test WM was disproven — but it was then confirmed in production under Mutter, whose event stream left records holding the literal frame offset `(14,49)`, and the next start landed those windows at the primary monitor's top-left with their titlebar under the GNOME panel. Capture no longer persists the cached origin at all: [[crates/scribe-client/src/main.rs#TerminalView#resolve_root_origin|resolve_root_origin]] reads the root-relative [[crates/scribe-client/src/monitor.rs#logical_window_origin|logical_window_origin]] instead, so the probe's invariant — the offset must not move on a resize — now guards that reading. Under openbox the offset settles at the constant frame delta, because `xdotool` reports the frame origin while the record holds the client origin.

Phase 0 moves the window and records the offset between the live, root-relative `xdotool` reading and the persisted record. Phase 1 resizes without moving and requires that offset to be bit-for-bit the same; a parent-relative capture would collapse it to the whole frame offset instead. Phase 2 restarts the client and requires it to land exactly where phase 1 left it.

### Tabs grow to the cap and divide the run

`tests/e2e/visual/tab-width.sh` (`just e2e-visual tab-width.sh`) measures the painted tab chrome in a 1400px window: one tab lights more than its 176px basis and at most `TAB_MAX_WIDTH` (230px) plus slack, and a second tab about doubles that ink.

It captures the client window itself (`import -window`) and crops the 36px strip. The earlier root-screen crop at the window manager's reported origin sat 20px low under openbox, into the pane card, whose full-width top outline lit 1394 of 1400 columns regardless of the tabs; that is what let the test pass for years while measuring nothing about them. The lower bound is what a fixed-basis tab fails, the upper bound is what an uncapped tab fails, and the two-tab ratio is what one tab sitting at an edge fails.

### Tab drag between and out of windows

`tests/e2e/visual/tab-drag-cross-window.sh` (`just e2e-visual-tab-drag-cross-window`) drives real X11 pointer drags across two Scribe windows and checks each outcome on the wire, not in pixels.

Phase 1 tears a window's middle tab out past its bottom edge and requires one `TransferTab` with a `Transferred` result, a third mapped window, no replacement `SessionCreated`, and the source left with its other two tabs. It then measures ink in both remaining tab slots of the source: after a release outside the window the titlebar's drag state used to outlive the gesture, and the tab that slid into the dragged slot was painted as a blank recess. Phase 2 drops a tab between a sibling's two tabs and requires one cross-window `MoveTab`, the tab at the marked slot, the destination showing it, and the destination window active. Phase 3 holds a window's now-only tab over the sibling and presses Escape with the button still down: no frame may leave and the source window may not move, which also proves a sibling target outranks the sole-tab window move. Phase 4 drops that last tab onto the sibling's panes, requires it appended last, and requires the emptied source window to close. Phase 5 drags the torn-out window's only tab out of it and requires no transaction at all and the window itself to have moved; with a sibling open on X11 this is the release-time placement, since the live compositor move is reserved for drags no sibling can catch. Phase 6 runs the palette's "Move tab to new window" and requires a `TransferTab`.

The oracle reads per-workspace leaves through `latest-leaf`, which searches every reported tree, because two windows report into one wire record and the newest tree belongs to whichever window spoke last.

Phase 7 overlaps two windows away from the source, raises each in turn, and drops a tab into the overlap: the tab must join the raised window's own tab (`wait-tabs-together`), since a tab lives in exactly one workspace. Every layout in the suite is written in logical pixels and scaled by `dev` from `tab-geometry-common.bash`, so `just e2e-visual-tab-drag-cross-window-hidpi` runs it unchanged at `GPUI_X11_SCALE_FACTOR=2` on a desktop twice the size; `e2e-visual-workspace-cross-window-hidpi` does the same for the workspace suite. Those runs are what the logical-pixel conversion in the monitor module is held to.

### Tab drag on Wayland

`tests/e2e/visual/tab-drag-wayland.sh` (`just e2e-visual-tab-drag-wayland`) runs the client as a Wayland client of a real compositor and drives the two drags whose Wayland path differs from X11.

The visual entrypoint's `SCRIBE_DISPLAY_SERVER=wayland` mode starts sway nested in the container's Xvfb through wlroots' X11 backend, because sway's headless backend has no pointer device and its clients would never get a `wl_pointer`. No X window manager runs and the client is started without `DISPLAY`. The script moves the pointer with xdotool on that Xvfb, which sway's X11 backend turns into its own seat's motion and buttons, so presses carry real serials; `swaymsg seat seat0 cursor set` was tried first and does not deliver motion to a surface holding an implicit grab, so a held drag never moved. It reads placement from `swaymsg -t get_tree`, and opens the second tab with `scribe action new-tab` since no X keyboard reaches a Wayland client. Phase 1 drags a window's only tab out past its bottom edge and requires the window itself to follow the pointer through the compositor's `xdg_toplevel.move`, with no `TransferTab` or `MoveWorkspace` on the wire and one window throughout. Phase 2 drags one of two tabs out and requires one `TransferTab`, a second toplevel the compositor placed, and the source left with one tab.

### Tab drag reorders in every bar

`tests/e2e/visual/tab-drag-reorder.sh` (`just e2e-visual-tab-drag-reorder`) drives a real pointer drag and is the only coverage that joins the two halves of tab reordering.

Both halves had unit tests and the seam between them had none: the titlebar suite proves a synthetic drag emits `TitlebarEvent::ReorderTab`, [[crates/scribe-client/src/tab_session.rs#TabSessions#reorder]] proves the model moves an entry, and nothing exercised the handler in between — which is where index translation, region scoping, and the wire report live. The oracle is the newest `ReportWorkspaceTree` frame, because tab order exists nowhere else: the tabs are identical shells on screen.

Phase 0 opens three tabs. Phase 1 drags the first onto the third slot and requires the reported order to become `second, third, first` — not merely different. Phase 2 requires the drag to have reached the wire at all, since the reported tree is the only place the order is durable. Phase 3 is the case the other phases cannot reach: it splits the window horizontally, because [[crates/scribe-client/src/pane_shell.rs#PaneShell#is_lower_region]] is `rect.y > 0.5` and only a stacked region renders its own bar, then drags inside that bar. Region-bar tabs shipped with no drag wiring, so every tab below the first region was unreorderable while the titlebar's own drag worked — phases 0 through 2 pass against that build and only phase 3 fails. It also asserts the region above did not move, since the strip is window-global and a swap applied at the wrong offset would reshuffle a neighbour. Both drag phases capture their bar, measure its painted-band width with the same detector as `tab-width.sh`, and divide that width by the tab count observed in the reported tree before choosing the first and third centres.

Layout chords dispatch from the pane's focus handle, so the script clicks back into the grid before the split: the drag it just performed leaves GPUI focus on a titlebar tab, where a chord never reaches the layout path.

Cross-region tab transfer deliberately does not change these phases: same-bar drags still use `TabSessions::reorder` and report the same leaf order. `tests/e2e/visual/tab-drag-cross-region.sh` now owns the atomic lower-bar→titlebar pointer route: it cancels a live gesture with Escape, then moves one retained tab subtree and requires the correlated `MoveTab`, one same-window full refresh, and no replacement `SessionCreated`. The cancel holds a titlebar tab over the lower bar, where a release commits a `MoveTab`, and sends Escape with the button still down. `--clearmodifiers` would release the button first and commit that drop before the key arrived. Its last phase splits the top region vertically and drags a titlebar tab from the left group's first slot into the right group, requiring the same atomic `MoveTab` between the two top-row workspaces: side-by-side regions share the titlebar strip, and this is the gesture the strip's whole-row reorder used to swallow. Phase 3 then drags a top-right tab onto the lower workspace's panes rather than its bar and requires the same atomic `MoveTab`, with the tab appended as that workspace's last. Its dragged tab is an inactive one, and the source must keep showing the tab it showed in every `ReportWorkspaceTree` the gesture produced, not only the last: a release that selected the dragged tab raced the move, so the final state could come out right by luck. Against the build with that selection restored the phase fails; checking only the final state passed against it. The oracle's `SessionCreated` rule is the one `assert-workspace-move` already applies: the client may re-attach the panes it shows after adopting the refreshed tree, and the server answers each with an id the single `SessionList` already named, so only an id that list never carried counts as a replacement session.

The cross-region suite's last phase kills and relaunches the client, then drags a tab between the side-by-side top groups and requires the move to land. The server's move ledger outlives the client and is keyed by the move id alone, so a relaunched client that numbered its moves from 1 again had its first drag answered with the replayed `Moved` of the old client's move 1, and nothing moved. That was every cross-workspace tab drag after a client restart or upgrade, and only a relaunch inside one server's lifetime can reproduce it.

### Warm multi-window restore drives the real client

`tests/e2e/visual/multi-window-restore.sh` (`just e2e-visual-multi-window-restore`) is the app-level oracle for the restart users actually perform: quitting with several windows open and relaunching brings every one of them back.

The server outlives the client and keeps every session, so nothing here is a cold restart, and a window opened after the relaunch must still be empty.

It is the warm counterpart of , and the two are complementary rather than redundant: nothing here is replayed. Each window comes back by claiming the window id the server still holds its sessions under, so the test fails if the client ignores `Welcome`'s `other_windows` (only one window returns), if it replays a snapshot over live sessions (every pane doubles), or if a deliberate new window sends the unnamed restart claim (it adopts a window the user already had instead of spawning a PTY).

Phase 0 closes the entrypoint's client and stops the daemon so exactly one window with sessions is left to adopt. Phase 1 presses Ctrl+Shift+N and requires the second window to map, to own a PTY of its own, and for both snapshots to reach disk. Phase 2 quits through the close dialog — Ctrl+Shift+D, then Tab off the safe Cancel default onto "Quit Scribe" — and asserts both windows exited *and* both snapshots survived, because a quit ends the client rather than the sessions. Phase 3 relaunches and requires exactly two windows, exactly one of them reopened from `other_windows`, and no cold-restart replay at all. Phase 4 presses Ctrl+Shift+N again and asserts the server spawned a new PTY, which an adopted window would not have needed.

Phases 5 and 6 are cold restarts of a Pi tab, with client and server both killed. Phase 5 sends the state edge the Pi extension sends and requires the restore to be `pi --session <file>`. Phase 6 lets the restored `pi` stub report its own resume command over OSC 7577 and requires the next restore to run exactly that command, which outranks the session file.

The wire tap is not interposed: the script quits and relaunches the client repeatedly, and the tap's renamed socket does not survive that.

### Update surfaces

`tests/e2e/visual/update-trigger.sh` and `tests/e2e/visual/update-dismiss.sh` are the scripted oracle for the `UpdateAvailable` / `UpdateProgress` / `TriggerUpdate` / `DismissUpdate` parity rows, driving a real server end to end (see ).

Nothing is stubbed on the client side. `tests/e2e/visual/fake-update-api.py` stands in for GitHub's releases API and the container is started with `SCRIBE_UPDATE_API_URL` pointing at it, so `scribe-server` decides on its own that a newer version exists and broadcasts `UpdateAvailable` on its normal 30 s startup check. `tests/e2e/visual/update-config.toml` is seeded through `SCRIBE_EXTRA_CONFIG` to turn the status bar's sparklines off, because they resample every 2 s and would swamp the one band the tests diff.

Both scripts share `tests/e2e/visual/update-common.sh`, which grows the window first — both bottom bands are on screen at the default size now that it is derived (see ), but a wider window spreads the status bar's left and right groups apart and leaves the centred CTA clear space of its own — then diffs the centred status-bar band before and after the broadcast. A non-zero delta proves the CTA rendered; the bounding box of the changed pixels is where the script actually moves the pointer and clicks, so the click cannot silently miss.

`update-trigger.sh` then presses Enter on the default "Update Now" and waits for the server's `client triggered update window_id=…` line — the server only logs that on receiving `TriggerUpdate` from that window — before capturing the CTA relabelled "Downloading..." and then "Update failed" as the server's real download and (deliberately invalid) signature check drive `UpdateProgress`. `update-dismiss.sh` Tabs onto "Later" instead, waits for `client dismissed update notification window_id=…`, and asserts the CTA band is once again pixel-identical to the no-update baseline.

Together they lock modal focus handoff from the pointer-activated CTA and modal-local Tab traversal: Enter must no longer remain captured by the CTA, and Tab must not escape to a titlebar control before the server log records the chosen action.

### Desktop notifications fire, coalesce, and focus on click

`tests/e2e/visual/notifications.sh` (`just e2e-visual-notifications`) is the app-level oracle for . The Bell parity row does not cover it: a bell reaches `Window::request_attention`, an entirely different mechanism.

Nothing is stubbed on either side. `scribe-hook-helper` posts real provider hook events to the real server, which broadcasts `AiStateChanged` to the window; delivery lands on `tests/e2e/visual/notify-daemon.py`, an actual `org.freedesktop.Notifications` service claiming the well-known name on a session bus started by the entrypoint under `SCRIBE_NOTIFY=1`. A recorded `Notify` call is therefore proof the client's zbus dispatcher ran, and the service records every call to a JSONL file the script asserts against.

Phase 1 minimizes the window (the lever on the default `when_unfocused` condition) and asserts a `Notify` arrives with `replaces_id = 0` and a summary naming the state. Phase 2 runs a second attention cycle on the same session and asserts the call carried `replaces_id` equal to the first id *and* that the service answered with that same id — the `replaces_id` contract, which a client that stacked toasts would fail. Phase 3 writes to the service's control FIFO to emit a real `ActionInvoked`, and asserts the client both reports the click and raises its window, observable from outside the process through `_NET_ACTIVE_WINDOW`. Phase 4 refocuses and asserts a further transition on the focused foreground pane fires nothing, which is what proves phase 1 was the gate opening rather than the path merely warming up.

### Dropped file paths insert into the pane

`tests/e2e/visual/drag-drop.sh` (`just e2e-visual-drag-drop`) is the app-level oracle for , driving a real XDND drag source against the running window.

`xdotool` cannot do this: a file drop is not pointer input but the XDND protocol — a ClientMessage handshake plus an X selection transfer. `tests/e2e/visual/xdnd-drop.py` is a genuine drag source on the same X server: it owns `XdndSelection`, walks the client's X11 backend through `XdndEnter` / `XdndPosition` / `XdndDrop`, and answers the client's own `text/uri-list` selection conversion.

The dropped path deliberately holds a space and a single quote, because surviving as ONE argument is the whole point of the ported quoting. The pane is parked at `cat` under the shared-pane rig, so the PTY echo is a byte-level oracle: phase 1 asserts `scribe-test wait-output` sees exactly the POSIX-quoted form, and phase 2 types a marker straight after the drop and asserts it arrives separated, which is the trailing space.

### Server autostart and stale-socket diagnosis

`tests/e2e/visual/server-lifecycle.sh` (`just e2e-visual-server-lifecycle`) is the app-level oracle for . The two halves are asserted separately because they fail separately.

Phase 1 plants a bound-but-unlistened socket — exactly what a crashed server leaves, so `connect` gets `ECONNREFUSED` rather than `ENOENT` — with no `systemctl` on `PATH`, so the autostart cannot succeed and the diagnosis is what the client is left holding. It asserts the client names the stale socket, tries the autostart anyway, and carries the diagnosis into the logged window-status failure rather than reporting a bare exit code.

Phase 2 replants the same stale socket and puts a `systemctl` shim on `PATH` that starts the real `scribe-server`. The shim stands in for the service manager only — systemd does not exist in a container — while the refused connect, the decision to start, the retry loop, the handshake and the mapped window are all the shipped code path. It asserts the client reaches `connected to scribe-server`, completes a `Welcome` handshake, requests exactly the fresh window's initial shell, adopts the created session into its pane, and maps a painting window.

### Window chrome bands stay on screen

`tests/e2e/visual/window-chrome-bands.sh` (`just e2e-visual-chrome-bands`) is the app-level geometry oracle for the tab/status-height contract, startup window sizing, terminal grid, prompt strip, and status controls.

The run starts at `tab_height=16` / `tab_bar_padding=0` / `status_bar_height=8`, so the fresh 120x36 window must be 1008x705. In that client process it captures the bottom 100px, hot-reloads only `status_bar_height=48`, captures again, requires a non-zero ImageMagick AE delta, measures exactly 8px then 48px, and requires the published pane rows to decrease. The pre-fix status renderer produces `status_bar_height AE=0`. It restores the 8px band, then hot-reloads tab height 60 and padding 20, requiring non-zero top-band deltas and exact 16, 60, and 80px tab rows. Every edit must republish pane geometry while the client pid stays fixed.

After restoring the 16px tab row and 8px status band, the suite fills the shared pane and proves row 36 plus the bottom status bar remain on screen, then raises a real prompt strip and requires its band to repaint without moving status. It finally restores the 80px tab row, creates a lower workspace through `ctrl+alt+-`, measures the lower bar at the same 80px, paints the lower pane red to locate its first content row, and enables application mouse tracking: a click inside the bar must emit no mouse report, while a click on painted grid must reach the pane. The lower bar's top is `PADDED_BAR_H + GRID_H / 2`, floored the way the paint floors it: [[crates/scribe-client/src/layout.rs#Rect#split]] divides a region by `height * ratio` in floats, so an odd grid puts the boundary on a half pixel. Rounding up instead started the scan one row inside the bar. The pane's ink is expected `PANE_INK_INSET` (17px) below the bar rather than flush with it, because a region-edge pane paints a card inside its placement rect: `PANE_CARD_MARGIN` of window ground, the card's `PANE_BORDER_WIDTH` hairline, then `PANE_CONTENT_PADDING`. The placement rect still begins exactly at the bar's bottom, so a pane that stopped reserving the bar still fails — its ink would start above the rect. Equalize and settings clicks at the compact status band's vertical centre must hit their controls. Captures use `import -window`, so every offset is window-relative and no WM decoration can shift the measurement. `measure_bar_height` in `tests/e2e/visual/tab-geometry-common.bash` finds the bar boundary from the pane card under it, not from a single right-edge column. Once tabs capped at 230px inside a 6px run inset, that column was bare ground from the strip down to the status bar, so the old trim-based scan reported a -1px bar and every suite built on it pressed its pill above the window. The helper now samples columns across the window and takes the row most of them agree is the first mark after at least 6px of ground: the pane card's top edge, `PANE_CARD_MARGIN` below the bar. A column under an open tab votes for nothing, because that tab's card runs unbroken through its bridge into the pane, and stray glyph rows are outvoted. Pixels are read through ImageMagick's `txt:` output because the E2E image carries no PIL. It returns the old detector's "last bar row" offset, unchanged on pre-tab-redesign captures.

### Titlebar paths stay compact

`tests/e2e/visual/titlebar.sh` is the blocking smoke for both titlebar renderers: the window titlebar and a lower region's own bar must each paint a compact tab title, vertically centred in the bar.

The title is located per bar rather than in a fixed crop, because the current chrome puts two other things in the same near-gray ink band. The focused tab's accent tick is a NEUTRAL muted gray whenever no project has named the workspace (see [[client#Client#Tab Bar]]), so it passes a "bright near-gray" filter and its full-width rule stretched the measured title box from 10px to 17px; rows spanning almost the whole scan are therefore dropped, since a title never does and a rule always does. A window holding more than one region also grows a workspace pill at each bar's left, whose label carries descenders a tab title does not, so a crop anchored at the bar's left edge measured the pill and read 4.5px low. The pill heads a project group whose frame runs on into the open tab ([[client#Client#GPUI Client Spike#Project groups in one region]]), so it has an outline rule of its own and shares the tab's; the scan takes the first pair of rules enclosing the pane's dark fill and passes over the pair enclosing the pill's lifted one. The open tab's card now wears its pane's outline and a short keyboard mark in that same muted gray ([[client#Client#GPUI Titlebar#The open tab joins its pane]]): the side outlines are one-pixel columns lit down most of the band, so those columns are dropped, and every remaining pixel in the outline's own colour (its top edge, corner, and the mark) is dropped with them, which leaves the far brighter title. Captures retry until the client has actually painted, because a debug-profile client can still be blank at a fixed sleep and an empty capture fails the assertions as though the titlebar had regressed.

### Published columns fit one rendered row

`tests/e2e/visual/pane-grid-width.sh` (`just e2e-visual-shared visual/pane-grid-width.sh`) is the app-level oracle for [[client#GPUI Client Spike#Pane Grid Sizing]]: the columns the client publishes must be the columns it paints.

The client owns no PTY, so nothing local contradicts an over-reported width — the extra column is clipped by the pane's `overflow_hidden` box and the application wraps the line. Only pixels can tell. Phase 0 reads the published `cols` out of the client log and confirms the PTY runs at it. Phase 1 prints a line of exactly that many characters and asserts it paints the same number of ink rows as a line one character shorter, and that its last character adds at least three quarters of a cell of ink: the PTY and the client's grid both widen with an over-published count, so nothing wraps and only that clipped cell gives it away. Phase 2 prints one character more and asserts the row count *rises* — the positive control, without which phase 1 would pass over a measurement that cannot see a wrap at all.

The oracle is ink rows compared against themselves rather than a golden image or an absolute pixel budget, so it needs no per-font tuning. It measures only the probe's two-row band, cut from the grid rect logged beside the published size so the pane card's outline stays out, hides the DECTCEM cursor, and paints from row 6 instead of row 0, keeping cursor blink and autowrap scroll out of the result. N-1 and N must have the same nonzero ink-row count; N+1 must add a row, making the positive control mandatory.

## Sandbox limits

The Docker harness keeps host services isolated, but unsupported hardware, platforms, topologies, profiles, and workflows require the sanctioned alternatives below.

### Host-only hardware and platforms

Real hardware and non-Linux operating systems remain outside the disposable Docker images.

- **Real GPU:** lavapipe is the default visual renderer. Ask the user before work that requires a real GPU; `SCRIBE_E2E_GPUS` is an explicit host opt-in, not an automatic fallback.
- **macOS:** terminal-image Metal runtime validation uses only the manual
  GitHub-hosted path in [[terminal-images#Native macOS Metal Validation]]. The
  Linux containers and package-only macOS release jobs do not stand in for
  native Metal behavior; every other macOS validation request still requires
  explicit user authorization.

### Network topology stand-ins

Real multi-machine discovery and transport environments are outside the single-host container topology.

Do not claim a real multi-machine, mDNS, or tailnet check. Use `scribe-test share-tap` and `scribe-test share-inject` for recorded or injected local frames, `scribe-test lan-peer` for a LAN peer, and `scribe-test remote-peer` for a tailnet peer. The focused recipes are `just e2e-visual-share`, `just e2e-visual-lan-approval`, and `just e2e-visual-remote-control`.

### Protocol version pairing

The local socket has no compatibility gate, so local-IPC version pairing is not a harness target.

Use `scribe-test remote-peer --refuse incompatible_version` as the sanctioned version-refusal check. It exercises the remote transport's typed compatibility refusal without inventing a local-IPC gate.

### Shell and build profiles

Runtime shell coverage and container binary profiles follow explicit matrices instead of host fallbacks.

- **nushell/PowerShell:** retain the out-of-scope rows in the [spec-018 limitation matrix](../specs/018-ai-tab-shell-env/verification.md); the functional image covers bash, zsh, and fish.
- **Instrumented builds:** use the debug profile only: `just docker-func profile=debug` or `just docker-visual profile=debug`. Other instrumented image profiles are unsupported.

### Same-host concurrency

Fixed image tags, output paths, and runtime namespaces make aggregate runs single-host serial workflows.

Parallel same-host runs are unsupported. Run `just e2e` and `just e2e-all-visual` serially, or use separate hosts.

### Performance

Performance validation uses the dedicated A/B script because runtime probes and isolated app identity fall outside E2E image orchestration.

Use `tools/perf-ab-rig/run-perf-ab.sh`. Its `--live` mode attaches to the isolated `scribe-dev` server and never restarts it; assess mode does not launch a GUI.

A live subset run exits non-zero when the metric it was asked for comes back `NOT-MEASURED`. A subset is always `INCOMPLETE` overall, because the metrics it did not select are never measured, so that verdict cannot be allowed to swallow the one that was requested. The scroll workload also refuses to measure unless the pane it owns holds focus both before and after its writer command is typed: keystrokes land wherever focus actually is, and a command that never reached its shell otherwise yields a sample taken from another pane. Failed arms copy the runtime probe and their before/after snapshots beside the report, since the work directory is deleted on exit.

Seeded sessions are attached before they are closed. Attachment ownership is per connection, and the server used to drop a `CloseSession` from a connection that never attached, returning nothing, while `scribe-test` still reports success because writing the message is all it did. A cleanup that only closes therefore leaks the seed on such a server while appearing to work.

### Packaging

Packaging uses an offline regression rig instead of install tests against the active workstation.

Use `tests/install/postinst-regressions.sh`; `just test-install-vulkan-guard` runs its Vulkan upgrade guard in a disposable Debian container.

### Change-class taxonomy

Every supported change class maps to a named sandbox recipe or path; exceptions map to a named limit above.

| Change class | Sandbox route |
| --- | --- |
| `server` | `just e2e`; focused work uses `just e2e-func <script>` under `tests/e2e/func/`. |
| `client rendering` | `just e2e-all-visual`; focused work uses `just e2e-visual <script>` under `tests/e2e/visual/`. |
| `CLI` | `just e2e-func func/cli-smoke.sh` (`tests/e2e/func/cli-smoke.sh`). |
| `protocol` | `just e2e-visual-workspace-ipc`; version refusal maps to **Protocol version pairing** above. |
| `persistence` | `just e2e`, which runs `tests/e2e/func/env-persistence.sh` with the keyring fixture. |
| `packaging` | **Packaging** above: `tests/install/postinst-regressions.sh`. |
| `AI launch` | `just e2e`, including `tests/e2e/func/ai-launch-smoke.sh` and the bash/zsh/fish shell matrix. |
| `sharing/remote` | `just e2e-visual-share`, `just e2e-visual-lan-approval`, and `just e2e-visual-remote-control`; real topology maps to **Network topology stand-ins** above. |

`.github/workflows/release.yml` builds and packages artifacts directly. Release workflows do not consume E2E images; `.github/workflows/e2e.yml` owns those images.

The host-isolation policy remains authoritative in [CLAUDE.md](../CLAUDE.md) and [AGENTS.md](../AGENTS.md); this section records its consequences and sanctioned alternatives.

## GPUI IPC Bridge

Unit tests for the GPUI client's  — the inbound coalescing drain and the outbound  — proving keystroke-before-output ordering and Zed-style 4 ms / 100-event coalescing over the frozen IPC protocol.

### Beads issue write reaches the wire

The outbound sink preserves one typed Beads verb, the displayed project root, and the status and assignee guards.

Its explicit empty-assignee fixture proves absence and an expected unassigned
value remain distinct across client protocol lowering.

### Coalesce collapses per pane

 folds an interleaved two-pane run into one buffer per pane, preserving first-seen pane order and byte order within each pane; an empty run yields an empty batch.

### Prompt marks split a pane's output run

A prompt mark or a suppressed-ED-3 snap closes the pane's open output entry, so  emits the bytes before it, then the event, then the bytes after it.

That ordering is what lets the drain anchor a mark against a grid holding exactly the output that preceded it.

### Rebuilds bound the output runs around them

A whole-pane rebuild between two output runs stays its own op: [[crates/scribe-client/src/ipc_bridge.rs#coalesce]] closes the run ahead of it, emits the rebuild, and starts a fresh run behind it that still coalesces normally.

The op survives a round trip back through the queue's re-coalescing rehydration, so the boundary holds on the path an overflowing inbound queue takes as well as on the ordinary one.

### Drain coalesces firehose

 batches a 300-event two-pane firehose into at most one `write_output` per pane per 100-event batch, so the total write count stays bounded while every pane's byte stream is reconstructed in exact order.

### Batch byte cap splits a drain

A 2.5 MiB backlog of 64 KiB frames — well under both the 100-event bound and the queue's own ceilings, so bytes are the only bound left — drains as at least three batches, none over [[crates/scribe-client/src/ipc_bridge.rs#MAX_BATCH_BYTES]], with every byte still delivered.

Before the cap the same backlog was one 2.5 MiB batch, so the split is the assertion that proves the bound is doing the work rather than the event bound.

### Oversize event drains alone

An event twice the size of [[crates/scribe-client/src/ipc_bridge.rs#MAX_BATCH_BYTES]], queued between two small ones, is drained as its own batch: the small event before it is flushed first and the one after it starts the next batch.

This is the half of the policy that says the cap bounds rather than rejects — an event too big for any batch still reaches the pane whole, because splitting a pane's bytes would tear its VTE stream.

The remote restore test for [[crates/scribe-client/src/ipc_bridge.rs#InboundSender#wait_applied]] follows an oversized remote event with another pane and requires both publications before readiness, with no repair request. [[crates/scribe-client/src/remote_connection/tests.rs#a_slow_replay_extends_the_probe_but_only_the_reply_releases_it]] advances virtual time through progress, a real reply and a missing reply.

### Keystroke before output

A keystroke enqueued on the  reaches the outbound channel promptly even with a 10 000-event backlog churning through the inbound drain, because the outbound path never traverses the drain.

The replay test for [[crates/scribe-client/src/main.rs#run_writer]] pauses the parser and requires the key on the wire before releasing it. The test for [[crates/scribe-client/src/main.rs#TerminalView#handle_root_key_down]] drives a GPUI arrow key during a pane mode change and checks deferred selection clearing and scroll position.

### Typing under firehose

Typing a full command while flooding the inbound drain between keystrokes preserves keystroke order on the wire with no per-key latency spike, the scripted no-reorder / no-stall check the launch gate requires.

### Create answers are claimed once each

Two `CreateSession` frames leave two claims outstanding, a clone of the sink claims both, and a third claim reports none left.

The clone matters because the reader holds one handle and the GPUI view another; the count is how a `SessionCreated` acknowledging an `AttachSessions` is told from the answer to a create.

The count is what decides whether the reader adopts a session the server already attached or attaches it itself, so a claim that leaked or double-counted would either replay a fresh session or leave a reattached one unattached.

### A batch that panics does not close the drain

A panic in one pane's work costs that pane its grid; every other pane keeps its work, the pane is repainted within per-pane bounds, and the workers keep running.

In [[crates/scribe-client/src/ipc_bridge.rs]], `a_batch_that_panics_costs_that_batch_not_the_drain` covers a panic that escapes the per-pane containment: the recovery hook is told the pane, one repair goes out, the queue stays open and the following event is applied by the same closure. Three tests drive a worker that reports contained panics. `a_pane_whose_repaint_always_panics_is_not_repainted_at_round_trip_speed` is the storm: every repaint panics and ordinary output applies between two of them, and twelve rounds must cost four requests, not twelve. `a_healthy_pane_sharing_batches_with_a_bad_one_is_never_struck` requires a pane coalesced with a panicking one to get its own first repaint at once. `a_pane_held_back_is_repaired_once_it_applies_cleanly_again` requires the owed repaint to go out with the pane's first clean batch, once, and a rebuild that applies to clear its history. `a_pane_that_used_its_repairs_is_retried_only_at_long_intervals` pins the time bound on the bookkeeping itself. `a_pane_is_repaired_by_attaching_again_so_its_images_come_back` pins the repair as an unsized `AttachSessions` followed by its `Subscribe`.

In [[crates/scribe-client/src/main.rs]], `a_panic_in_one_pane_does_not_cost_the_others_their_batch` panics one pane's operation in a real batch and requires the other pane's operations on both sides of it to be applied and its grid kept. `a_batch_panic_leaves_no_lock_or_pane_unusable` poisons a real pane and the `attached` set the way a prompt-mark op would, shows that every later batch then resolves to nothing, and requires the recovery hook to restore both so output reaches a fresh grid. `a_presenting_pass_that_panics_replaces_the_pane_and_keeps_running` covers the pacer and expiry path: the task keeps going, the poisoned pane is replaced each time, a healthy pane's clean pass buys the bad one nothing, and its repaints stop at the per-pane bound. `a_panic_on_the_ipc_thread_marks_the_window_disconnected` covers the thread guard.

### Named create answers take their own request

A create answer or refusal that names its launch id is paired with the request that carried it; one that names nothing keeps the arrival-order pairing.

In [[crates/scribe-client/src/ipc_bridge.rs]], `a_named_answer_claims_its_own_request_past_a_stale_one`, `a_named_refusal_retires_only_its_own_request` and `requests_sharing_a_launch_id_are_claimed_oldest_first` cover the queue itself: a named claim skips an unanswered older request and carries its own origin after the latch, a named refusal removes one request and leaves arrival order intact for the rest, and duplicates of one id are taken oldest first. `a_new_connection_marks_what_the_old_one_took_and_trusts_arrival_order_again` pins which creates a new connection marks as lost, the written one and not the queued one, and that the origin latch is lifted with them.

In [[crates/scribe-client/src/main.rs]] the reader tests dispatch real frames. `a_refused_tab_create_does_not_turn_the_next_split_into_a_tab` and `a_refused_split_does_not_turn_the_next_tab_into_a_pane` are the reported failure in both directions, including the refused action reporting `Failed` and the next one completing with its own session. `an_unanswered_create_does_not_shift_a_named_answer` is a create the server dropped without a word, and `a_named_answer_claims_its_request_after_a_list_named_the_session` the case where a `SessionList` names the session first. `an_answer_naming_nothing_still_claims_the_oldest_request` pins the older-server fallback, shift included. `an_unnamed_frame_from_a_naming_server_claims_no_request` and `arrival_order_returns_with_a_connection_that_has_named_nothing` pin the latch: once a connection has named an answer, an unnamed frame for a session the strip does not hold takes no request, and a new connection starts in arrival order again. `an_unnamed_error_is_parked_for_a_toast_and_only_an_unnaming_server_loses_its_origin` sends the server's discarded-input error on both kinds of connection: each parks one sanitized line for a toast, and only the connection that names nothing loses its origin fallback.

The GPUI half runs the real view headlessly. `a_refused_create_does_not_hand_its_launch_binding_to_the_next_session` refuses a Pi tool tab and requires the next plain tab to keep its own shell binding, and `a_refused_split_closes_the_pane_that_was_waiting_for_it` requires the empty pane to go and focus to return to the surviving one. `a_session_with_no_reported_launch_id_takes_the_oldest_binding` and `a_refusal_naming_nothing_leaves_the_waiting_pane_alone` pin the same two paths against a server that names nothing. `a_peer_session_does_not_take_the_binding_of_a_create_in_flight` lists a peer's id-less session while the owner's Pi tab is in flight on a naming connection and requires each session to end with its own binding; `a_queued_pane_is_taken_only_by_the_session_that_answers_it` in [[crates/scribe-client/src/pane_shell.rs]] pins the same rule for a waiting pane, and that an answer whose pane was closed is told apart from a session nobody asked for. The wire and server halves are in [[protocol#Server Messages#Session Events#Create answers name their request]].

### The first list settles the creates of earlier connections

A create written before a redial is retired by the first list that does not name it, and answered by one that does. A create still queued is delivered.

Both tests run the real view and reader in [[crates/scribe-client/src/main.rs]]. `a_split_lost_with_its_connection_is_retired_and_a_queued_one_is_sent` splits once with the frame written and once with it still queued, then redials. The first split's pane and binding go and its agent action reports `Failed`, while the second is sent and filled by its answer. `splits_answered_only_by_the_next_list_fill_their_panes` has the list name the launches of two lost splits and requires each session in its own pane, attached to the new connection and out of the strip. `a_replayed_split_answered_only_by_a_list_has_one_place` does the same for a cold-restart replay. See [[client#GPUI Client Spike#Session Lifecycle#Creates lost with their connection]].

### A create cancelled by its closed pane closes its session

A split closed before its answer has the session closed once the answer names it, and nothing else is closed.

`an_answer_to_a_closed_split_closes_its_session` in [[crates/scribe-client/src/main.rs]] splits with an agent action waiting, then closes the pane or its whole tab. The answer is a `SessionCreated`, one taken just before the close, or the first list after a redial. Each time exactly that session is closed, it is filed nowhere, its binding is gone and the action is reported once. An unnamed answer and a refusal close nothing. `closing_a_refused_split_spares_the_next_shell` has an unnamed answer paired with the wrong request before the pane is closed: that shell becomes a tab. See [[client#GPUI Client Spike#Session Lifecycle#Creates cancelled by closing their pane]].

### A split's answer only ever fills its own pane

A split answered at any point of a reconcile pass ends up in the pane that asked for it. It never displaces the session of the focused pane.

`an_answer_landing_mid_pass_is_left_for_the_next_one` in [[crates/scribe-client/src/main.rs]] holds the parked workspaces, which the pass takes right after it has read the launch ids, publishes the answer from another thread in the reader's order and lets go. `answers_that_share_a_frame_never_share_a_pane` answers a split and a new tab, and then two splits, before one frame, from a server that names its answers and one that does not, and requires disjoint tabs. `an_attach_echo_after_the_close_claims_no_split` has an unnamed server acknowledge an attach after its pane was closed, with another split waiting.

`a_split_whose_tab_ended_becomes_a_tab_in_the_background` ends the tab before the answer arrives. With a frame in between, the shell becomes a tab of the region, which goes on showing and typing into the tab it showed; without one it takes its tab over on screen. `an_answer_landing_while_its_tab_ends_keeps_the_tab` lands the answer in the middle of the pass that finds the tab ended. `a_split_that_ends_before_it_is_placed_gives_its_pane_back` starts and ends the split's shell within one frame, or ends it while the link is down, and `a_key_never_reaches_a_split_in_a_hidden_tab` types before the frame that places an answer.

`a_tab_whose_region_is_gone_opens_beside_the_others` ends a region's last shell while a tab asked for in it is starting: the tab joins the region that is left, beside its tab. `a_seed_leaves_no_empty_region_behind` ends the only shell while a workspace split's seed is starting. See [[client#GPUI Client Spike#Pane Session Reconciliation]].

### A refused create retires what it queued

A create the server refuses by name gives back its pane, its restored tab and its region, so no later session is paired with what the refused one left behind.

All of these run the real view headlessly in [[crates/scribe-client/src/main.rs]]; the first four replay a cold-restart snapshot against a naming server. `a_refused_replay_split_leaves_every_other_pane_in_its_own_tab` refuses a restored split and requires the next tab's session to fill its own tab's tree rather than the refused split's pane, and the replay to finish. `a_refused_replay_root_hands_its_tab_to_the_surviving_split` refuses a restored tab's root and requires the surviving split's session to own the tab and become a strip tab, and `a_closed_replay_root_hands_its_tab_to_the_surviving_split` the same when the user closes the root's pane before its answer. `a_refused_replay_tab_with_no_other_pane_is_dropped` requires the next answer not to take the refused tab's tree. `a_refused_workspace_seed_takes_its_region_and_spares_the_next_split` refuses a workspace split's seed and requires the region to go, the minted workspace to be closed on the server, and the next pane split's session to fill its own pane. `a_refused_split_does_not_hide_the_tab_created_after_it` delivers a split's refusal and a new tab before one pass and requires the new tab on screen with the keyboard. `a_replay_against_a_server_that_names_nothing_still_pairs_in_arrival_order` pins the fallback: unnamed answers fill the restored tabs and panes in the order they arrive. `a_replay_that_cannot_be_asked_for_still_ends` replays into a full outbound queue, which neither answers nor refuses.

### Refused create leaves nothing to claim

A `create_session` refused by a closed writer leaves no claim behind, so the next `SessionCreated` — which cannot be that request's answer, because the request never went out — still takes the attach path.

### Resize before key input

A `Resize` enqueued on the sink before a `KeyInput` is delivered first, since the IPC-writer channel is a single ordered FIFO.

### Sink reports closed writer

`IpcSink::key_input` returns [[crates/scribe-client/src/ipc_bridge.rs#SinkError]]`::Closed` rather than panicking when the writer task has dropped its receiver.

### Inbound queue bounds a firehose

A pane firehosed thirty-two times past the byte ceiling with no drain running leaves at most [[crates/scribe-client/src/ipc_bridge.rs#INBOUND_QUEUE_EVENTS]] events and [[crates/scribe-client/src/ipc_bridge.rs#INBOUND_QUEUE_BYTES]] of payload buffered.

The same assertion covers the other half of the policy: the pane whose events were evicted is recorded as owing a resync, because a drop the drain never hears about is a pane left silently wrong.

### Overflow resyncs the dropped pane

After an overflow, the drain sends exactly one `RequestSnapshot` for the dropped pane once it has caught up — the client-detected resync ([[crates/scribe-client/src/ipc_bridge.rs#PendingResync#settle]]) that keeps a bounded queue from losing screen state.

### Outbound queue refuses at its cap

Filling the sink to [[crates/scribe-client/src/ipc_bridge.rs#OUTBOUND_QUEUE_FRAMES]] and then pushing further keystrokes refuses every one of them with `SinkError::Refused` and raises a tear request, instead of evicting anything already queued.

Draining afterwards must yield the original run byte for byte, in order, with nothing extra: that is the assertion that distinguishes this policy from the inbound one, since a single evicted `KeyInput` would hand the server a truncated command line that then runs.

### Torn connection discards uncertain input

[[crates/scribe-client/src/ipc_bridge.rs#OutboundTear#wait]] stays parked while the queue is healthy and resolves as soon as a send is refused, which is what lets a refusal interrupt the wedged write rather than wait it out.

[[crates/scribe-client/src/ipc_bridge.rs#OutboundReceiver#requeue]] must discard uncertain input. Local connection-end discard drops queued keys, paste and answers to server questions but retains other work. A remote disconnect clears the entire old outbox. Only attachment, measurement, repair and probe traffic is admitted while the replacement stream restores the window.

### An answer stays with the connection that asked

Clipboard, agent, LAN and phone-control answers still queued when the connection ends are dropped with it, one stamped before the end is refused afterwards, and one whose write failed is not put back.

### Wedged socket tears at the cap

[[crates/scribe-client/src/ipc_bridge.rs#write_or_tear]] driven against a writer whose `poll_write` is permanently `Pending` returns `Torn` once the queue fills behind it, proving the refusal cancels the wedged write instead of waiting it out.

The cancelled input frame must not return to the queue. Reconnection drops the remaining queued input rather than risking a partial command or duplicate execution on another stream.

## GPUI Sync Frame Queue

Unit tests for the ported  —  sitting in front of  — proving `CSI ? 2026` commit boundaries survive IPC chunking and that expiry and catch-up match the winit client.

### Splits committed burst across IPC boundaries

A synchronized-update frame chunked across four IPC messages (BSU split mid-escape, body in two parts, ESU last) is reassembled by  into exactly one committed burst, so a single  hands the terminal the whole frame with its original markers intact.

### Preserves per-commit boundaries

A tail frame followed by two distinct sync commits drains as three separate frames, so each `CSI ? 2026` commit reaches `feed_output` as its own burst rather than being concatenated.

### Restarts a broken marker match at the next escape

A near-miss marker, two adjacent bare escapes and a short CSI all pass through byte for byte, and the real marker behind them still commits as its own frame.

The scan restarts at the next escape rather than backing up a byte at a time, so these are the inputs that would expose a mis-placed restart.

### Releases a marker prefix that never completes

A message ending on a partial marker withholds those bytes; the next message proves they were ordinary output, so they are released ahead of the real marker behind them rather than being dropped or reordered.

### Passes a run of bare escapes through intact

Sixty-four consecutive escapes — the input that restarts the match on every byte — reach the terminal unchanged with only the trailing escape withheld, so the worst case for the scan neither swallows bytes nor grows the held prefix past a marker.

### Presents one burst per redraw when caught up

With a backlog below ,  applies one committed burst then stops with  `HasMore`, so light traffic animates incrementally one frame per redraw.

### Drains through backlog past threshold

Once the queue depth exceeds the catch-up threshold, a single `drain_until_frame` replays every backlogged burst to the latest frame and reports `Drained`, so stale frames never pile up under a firehose.

### Rebuilds the snapshot once per presented burst

A backlog past the catch-up threshold reaches the target as six advanced frames and exactly one snapshot rebuild, so the frames the pacer drains through cost a parse and nothing else, while a caught-up pane still rebuilds once per presented burst.

An empty queue does not reach the target at all, so a pacer tick on an idle pane publishes nothing.

### Applies a rebuild as its own burst

A rebuild preceded by [[crates/scribe-client/src/sync_frames.rs#flush_before_rebuild]] behind a queued commit and a still-open `CSI ? 2026 h` reaches the target as a frame of its own, concatenated onto neither.

The queued commit lands first and the half-open update is sealed and committed rather than dropped, which is the ordering a `SessionReplay` depends on: folded into a neighbouring commit it would be swallowed by a synchronized update the pane it replaces had opened. The whole boundary publishes one snapshot: the frames it clears out of the way are replaced by the rebuild before anything paints.

### Flushes raw sync update on expiry

An unterminated `CSI ? 2026 h` arms a 150 ms raw deadline via ;  commits nothing before the deadline and, at it, appends the BSU-stripped bytes as a frame so the buffered output still reaches the terminal.

### Flushes parser sync update on expiry

A committed frame that opens but never closes a synchronized update arms the VTE parser's own timeout;  commits the held bytes at the deadline and clears the parser timeout.

### Split sync frame reaches terminal whole

Driving a four-way-split synchronized frame through the queue into a real  renders the committed content, proving the queue never advances the VTE processor with a torn frame.

### Advancing a frame defers the snapshot

[[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#advance_output]] moves the grid while every reader keeps the snapshot it already holds, so a frame the pacer skips builds no viewport of its own.

[[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#publish_content]] then catches the snapshot up to everything advanced since the last one, and a second publish rebuilds nothing — the deferral is a coalesced rebuild, never a dropped one.

The existing deferred-publication test also asserts unchanged row identities survive coalesced advances, both modified rows are captured, and cursor-only movement publishes a new cursor without replacing text rows. A later multi-row advance proves damage was not lost between publications.

The image-scroll regression sends accepted Begin/Update/Commit records in both directions over full and partial regions. Staging exposes neither new text nor image scene; commit updates noncursor rows as well, preserves unaffected row identities, and resumes ordinary row reuse afterward.

## GPUI URL Detection

Unit tests for the GPUI client's ported  scanner —  over Zed's Alacritty fork — proving byte-for-byte parity with the winit detector across hard-break joins and OSC 8 handling.

### Observed opener lifecycle

Controlled children prove [[crates/scribe-client/src/url_detect.rs#wait_for_open]] stays bounded: cancellation and a short injected deadline both kill, reap, and join a hung `sleep`.

Starting a succeeding child before cancelling the hung one proves latest-click supersession does not block the new result. The system `false` executable (`/usr/bin/false` on macOS, `/bin/false` on Linux) exits 1 to prove a spawned `code --goto` child stays the final command and never invokes the fallback opener. Using an existing executable avoids a race with concurrent forks that can leave a freshly written script busy. A unique missing opener preserves `ErrorKind::NotFound` and the final command name, while target fixtures retain URL scheme, absolute file URI path, and resolved absolute path metadata for the classifier's stat gate. OSC 8 absolute image targets, including spaces and colon suffixes, survive detection verbatim, pass the activation gate, and retain path metadata without a scheme. Allowlisted URLs still pass; unknown schemes, empty targets, and option-like strings remain gated.

### Explicit hyperlink segment geometry

Hovering either half of a wrapped OSC 8 path in adjacent table columns returns both segments of that path alone. Hit tests exclude gutters and cells outside a partial middle row.

The two-column fixture emits runs in A, B, A, B order and expects exactly two targets. A separate case checks that different IDs, different URIs, independent anonymous opens and runs separated by a blank row stay distinct.

### Delimited absolute paths retain their root

The path scanner keeps the leading slash when an absolute path follows a quote, backtick, parenthesis, or equals sign, without reclassifying the interior slash in a bare relative path.

Single-quoted, double-quoted, backtick-quoted, parenthesized, and equals-prefixed paths produce the exact rooted path. `PATH=/usr/bin:/opt/bin` remains one span, while explicit and bare relative forms keep their prefixes.

### Bare relative paths keep their leading punctuation

A bare relative path may itself start with `.`, `_`, `-`, or `~` rather than only an alphanumeric, matching what [[crates/scribe-client/src/url_detect.rs#is_path_token_char]] already allows mid-token.

Before this, [[crates/scribe-client/src/url_detect.rs#detect_path_prefix]] rejected the leading character at the scan position it started from, then matched one character later, so `.impeccable/mocks/beads-board-signal-theme.html` was detected and opened as `impeccable/mocks/beads-board-signal-theme.html` — a path that does not exist.

`.impeccable/mocks/beads-board-signal-theme.html`, `_private/notes`, `-draft/notes`, and `~alice/notes` each keep their leading character exactly, alongside each other in one line so none steals a neighbor's prefix. The `./`, `../`, and `~/` explicit forms keep matching first, unaffected by widening the bare-relative start set.

### Tab references are links Scribe opens itself

A whole `scribe://tab/<uuid>` reference is detected, with trailing punctuation stripped, while a malformed reference, one with trailing characters, or another `scribe://` kind is not.

The OSC 8 activation gate still rejects the reference, proving tab links never join the OS opener's allowlist.

### Backticks terminate detected URLs

The URL scanner excludes a closing backtick from a URL embedded in inline code so the OS handler receives the exact URL.

### A relative path resolves against the pane's CWD

[[crates/scribe-client/src/url_detect.rs#resolve_path]] turns a detected path into what the OS handler is actually given, which is the half of opening a file link that can be tested without spawning anything.

A relative path joins onto the pane's working directory and loses the `./` the detector matched on; a `..` segment survives, because collapsing it lexically names a different file whenever a symlink sits on the path. An absolute path ignores the CWD but still loses its `.` components. With no CWD the path is handed over unresolved rather than resolved against this process's directory — which is Scribe's, not the shell's, and would open the wrong file silently.

## GPUI Terminal Selection

Unit tests for the ported  state —  and its vi-mode wrapper — proving cell/word/line granularity, `WRAPLINE`-aware extraction, and copy-on-select over Zed's Alacritty fork.

### Cell selection extracts a substring

 over a single-row cell range returns exactly the covered characters.

### Reversed cell selection normalizes

A range whose start is after its end extracts the same text as the forward range, because  orders the endpoints first.

### Word bounds snap to word characters

 expands a cursor inside a token to the full word, treating `_` and other identifier punctuation as word characters.

### Word bounds on a delimiter select one cell

A cursor resting on a whitespace delimiter yields a single-cell word range rather than swallowing an adjacent word.

### Line bounds span the full row

 returns the first through last column of the logical line for a non-wrapped row.

### WRAPLINE joins a wrapped row without a newline

 joins a row that ends with the `WRAPLINE` flag to its continuation row without inserting a newline.

### Hard line break inserts a newline

A selection spanning two rows separated by a hard line break (no `WRAPLINE`) is extracted with a `\n` between them.

### Word bounds follow a wrapped line

 crosses a `WRAPLINE` boundary so a word split across two screen rows selects as one token.

### Line bounds span a wrapped logical line

 follows `WRAPLINE` flags to cover every screen row of a wrapped logical line.

### Contains-cell honors selection shape

 includes only the partial first/last rows and every full middle row of a multi-row selection.

### Selection state copies on select

 returns the selected text after a cell/word/line gesture and `None` for an empty selection.

### Extraction skips cells the grid no longer holds

A range wider or taller than the grid extracts only the cells that exist, and a range starting past the last column contributes nothing on that row, instead of indexing past the grid.

### Word drag extends by whole words

 in word mode extends the range by whole words from the double-click anchor to the drag point.

### Vi mode toggles and moves the cursor

 enters copy mode,  moves the vi cursor, and motions are no-ops while vi mode is inactive.

### Selection projects onto visible rows

 turns a multi-row selection into one inclusive span per painted row: the first row starts at the anchor column, middle rows span the full width, and the last row stops at the drag column.

### Scrollback selection follows the offset

A selection anchored in the scrollback paints nothing at the live bottom and lands on the matching screen row once the viewport scrolls onto it.

That is what keeps the highlight attached to content rather than to a screen position.

### Empty selection paints nothing

An empty range (a plain click), a zero-row viewport, and a zero-column viewport all yield no spans, so the paint path never has to guard against a degenerate highlight.

## GPUI Painted Pane Bounds

Painted pane bounds expose hit rectangles only for sessions in the current layout.

### Hidden tabs retire hit rectangles

Preparing a frame drops a hidden tab's stale rectangle while preserving the separate left and right rectangles of two visible split sessions.

## GPUI Animation Policy

Unit tests for  —  — proving the config/override motion policy resolves correctly, transitions clamp to the 150 ms budget, and the disabled path yields a zero duration for byte-identical screenshots.

### Config default enables motion

With `appearance.animations` true and no environment override,  leaves motion enabled.

### Config false disables motion

Setting `appearance.animations` to false disables motion even without the environment override, so the config key alone acts as the reduce-motion user setting.

### Truthy env override forces motion off

A truthy `SCRIBE_DISABLE_ANIMATIONS` value (`1`, `true`, `yes`, `on`, case- and whitespace-insensitive) force-disables motion even when the config bool is true, the E2E determinism hook.

### Falsy env value leaves config in charge

A falsy, empty, or unparseable override value leaves the config bool in charge, so a stray `SCRIBE_DISABLE_ANIMATIONS=` never silently kills motion.

### Enabled duration clamps to 150 ms

 clamps an over-budget request to the 150 ms `MAX_TRANSITION` cap and passes a within-budget request through unchanged.

### Disabled duration is zero

When motion is disabled, `duration` returns `Duration::ZERO` and  builds a zero-length animation, so GPUI paints the end state on the first frame.

## GPUI Terminal Search

Unit tests for , the ported regex find-in-terminal state, proving whole-grid match collection and forward/backward cycling with wraparound.

### Cycles matches with wraparound

 and `select_prev` advance the highlighted match in reading order and wrap at both ends of the match list.

### Match endpoints cover the whole hit

A collected  reports inclusive start and end cells that span the entire matched run.

### Empty and unmatched queries stay valid

An empty query, a valid regex with no matches, and an invalid regex are handled without panicking — the first two yield an empty search and the last returns `None`.

## GPUI Smart Selection

Unit tests for , the ported iTerm2-style regex matcher, proving precision ranking, capture-parameter expansion, and rule-compilation errors.

### Highest-precision rule wins

 returns the highest-precision rule's match when several rules overlap the cursor.

### Legacy capture parameters expand

 expands a legacy `\0` parameter to the full matched text and labels the action by rule and kind.

### Invalid regex reports an error

A rule whose regex fails to compile is recorded in 's `errors` rather than aborting compilation.

## Drag-drop path insertion

Unit tests for , the ported shell-aware quoting for dropped file paths, proving each shell's escaping and the trailing-space insertion payload match the legacy client byte-for-byte.

### POSIX quoting escapes single quotes

 wraps the path in single quotes and rewrites embedded quotes as `'"'"'`, leaving quote-free paths simply single-quoted.

### Fish quoting escapes backslash and quote

 escapes backslash and single-quote with a backslash inside the single-quoted string, matching fish's quoting rules.

### PowerShell quoting doubles single quotes

 doubles each single quote inside the single-quoted string, the only escape PowerShell needs.

### Nushell raw-string fencing

 uses a plain single-quoted string when no quote is present and otherwise emits a raw string, widening the `#` fence until it no longer collides with the path.

### Shell dispatch selects quoter

 routes to the fish, PowerShell, or nushell quoter by shell name and falls back to POSIX quoting for anything else.

### Insertion appends trailing space

 appends a single trailing space to the quoted path so the shell treats it as a complete, separated argument.

## Window geometry compat

Unit tests for  and for the live-window capture/restore pair that persists geometry across restarts. They prove old-client geometry insets correctly under the new titlebar, and that each window state survives a quit.

A GPUI window round-trips through a record, and windowed, maximized, minimized, and fullscreen are each restored as themselves rather than collapsing to the `maximized: bool` the record used to carry.

### Legacy geometry gains titlebar inset

An unnormalized legacy geometry grows in height by  so the terminal area below the in-window titlebar keeps its old size, while position and monitor survive unchanged.

### Normalization is idempotent

Running  a second time on already-normalized geometry returns it unchanged, so a save-and-reload never insets twice.

### Maximized geometry keeps its size

A maximized legacy geometry keeps its stored size (the compositor overrides it on restore) but is still marked normalized.

### Out-of-range legacy size is clamped

A hostile or corrupt oversized geometry is clamped into the accepted range so the restored window stays usable, satisfying .

### Default geometry is already normalized

A freshly-created  is already in the new coordinate system, so normalization is a no-op on it.

### Legacy TOML lacks the normalized flag

A `state.toml` written by the old client has no `titlebar_normalized` key; it deserializes to `false` (via `serde(default)`) and therefore triggers the one-time normalization.

### Sanity range rejects extremes

 rejects zero, too-small, and too-large edges and accepts the range boundaries.

### Live bounds round-trip through a record

A live window's `Bounds` captured by  and reopened through  returns the identical origin and size.

The record is also already marked normalized: a capture off a GPUI window is in the new coordinate system, so a save-and-restore cycle must not inset it under the custom titlebar a second time.

### Maximized record reopens maximized

A record whose state is `maximized` yields `WindowBounds::Maximized`, so the window is maximized from its first frame instead of being resized a frame later the way the winit client's async `set_maximized` was.

### X11 restore has one state transition

X11 creation strips maximized and fullscreen bounds to their saved windowed rect, leaving Scribe's idempotent EWMH ADD as the only state transition while windowed bounds stay unchanged.

This removes the cross-connection race between GPUI's toggle and Scribe's assertion without changing Wayland's native creation request.

### Legacy maximized bool folds into the state

A record written before `WindowState` existed carries `maximized = true|false` and no `state`; the load path folds the bool into `Maximized`/`Windowed` and never writes it back out.

The fold runs on load rather than inside the geometry-compat normalization, which short-circuits on `titlebar_normalized`: records written by the intervening client are already normalized and still carry the bool, so folding there would silently drop their maximized state on the first start after upgrade.

### Minimizing a maximized window keeps it maximized

Observing a window that is both hidden and maximized yields state `minimized` with restore state `maximized`, and that record reopens through `WindowBounds::Maximized` at the pre-maximize rect.

This is the live bug the state model exists for: GPUI's X11 `is_maximized()` is `!hidden && maximized_vertical && maximized_horizontal`, so minimizing a maximized window and quitting used to persist "windowed" and bring the window back unmaximized. Minimizing from plain windowed still restores to windowed, and fullscreen still wins over the maximized bits a window manager leaves set underneath it.

### Fullscreen record reopens fullscreen

A record whose state is `fullscreen` yields `WindowBounds::Fullscreen`, which the old `maximized` bool could not express at all — a fullscreen window used to come back windowed at the fullscreen rect.

A hand-broken record that claims to unminimize into minimization is read as windowed rather than looping.

### Pre-maximize rect survives the transition

The capture that first sees a window maximized reads the windowed rect off the previous record and stores it as the restore rect; later maximized captures carry it forward unchanged, and unmaximizing drops it.

EWMH 5.7 makes restoring the pre-fullscreen geometry the window manager's job, and a maximized window's own bounds are the work area, so the rect to return to can only come from the reading taken before the transition. It is what `WindowBounds::Maximized`/`Fullscreen` are handed, since GPUI documents those bounds as the restore size.

### A maximized record still has an origin to re-assert

A maximized record answers `restore_origin` with its pre-maximize origin, or its own when a legacy record captured none, so the restore has a placement to assert instead of taking whatever monitor the window manager picked.

The window manager owns a maximized window's size, not its monitor, and the monitor follows the origin. The pre-maximize origin is preferred because it is on the same monitor *and* is where the window returns to when the placement move unmaximizes it. A windowed record keeps answering with its own origin, and a record captured without one (Wayland) answers `None`.

### An unexposed origin is never invented

A capture handed no origin — the caller's answer on a backend that does not report one — persists `x`/`y` of `None`, keeps the real size, and has no placement to re-assert.

The capture used to store the bounds origin unconditionally, so Wayland's `(0, 0)` was written as if it were a real position. The layout clamp cannot undo that: off X11 the connected-monitor list is empty, which it reads as "unverifiable, keep the record". This pins the whole chain — a position-less record survives the clamp position-less and reopens at the fallback origin, so a later X11 start places the window by default rather than in the screen corner.

### Position-less record keeps the fallback origin

A record whose `x`/`y` are `None` reopens at the caller's centred fallback origin rather than at `(0, 0)`, while still taking its saved size.

Wayland never exposes a window's origin, so the capture stores `None` instead of a bogus `(0, 0)`; honouring the fallback is what stops a later X11 launch from restoring into the screen corner.

### The font zoom level round-trips

A capture leaves `zoom` at the neutral level for the caller to fill in with [[crates/scribe-client/src/window_state.rs#WindowGeometry#at_zoom]], exactly as it leaves the virtual desktop, and the filled-in record survives a TOML round trip and the layout clamp unchanged.

The round trip is taken with `restore_rect` present on purpose: it serializes as a TOML table, and a bare key emitted after a table would be read back as part of it, so the field's declaration order in the struct is load-bearing. A record written before the field existed carries no key and restores unzoomed through `serde(default)`.

### Pinned boards round-trip

A capture pins nothing itself, leaving the workspaces to the caller's [[crates/scribe-client/src/window_state.rs#WindowGeometry#with_boards]] exactly as it leaves the zoom level, and the filled-in record survives a TOML round trip.

The round trip is taken with `restore_rect` present for the same reason the zoom's is: the pinned list is an array, which TOML writes as a bare key, and one emitted after a table would be read back as part of it. A record written before the field existed restores with no board pinned.

### Pinned lanes round-trip

A capture pins no lane itself, leaving the workspace/queue pairs to the caller's [[crates/scribe-client/src/window_state.rs#WindowGeometry#with_boards]] exactly as it leaves the board pins, and the filled-in record survives a TOML round trip.

The round trip is taken with `restore_rect` present for the same reason the board pins' is: the array is a bare key, and one emitted after a table would be read back as part of it. Two distinct workspaces each carry their own queue, so a collapse into one entry would show up in the round trip. A record written before the field existed restores with no lane pinned.

### Board furniture travels as one value

Board pins, lane pins, non-default heights and the text scale move between the board store and the geometry record as one [[crates/scribe-client/src/window_state.rs#BoardFurniture]].

`board_furniture_survives_the_geometry_record` in [[crates/scribe-client/src/beads_board.rs]] takes the furniture of a store with all four set, puts it in a record, sends the record through TOML, and restores a fresh store from what comes back: the same path the capture and both restore sites use. The restored store's furniture equals the original.

### The record's keys are a file format

A fully populated record is written under exactly the keys every earlier build reads, in the same order, with `restore_rect` as the one trailing table.

The test pins the list by name, so grouping the board fields in memory, or any later regrouping, cannot change what is on disk without failing here.

### A save replaces the record whole

Saving a window's geometry goes through a temp file, fsync and rename, so the record is never rewritten in place.

A second hard link to the record as first written still holds that complete record after a second save, the path holds the complete new one, and no temp file is left. Written in place, the first name would show the new bytes and, for a moment, none: a crash there left a record that does not parse, and the window came back at the default size without its zoom or board pins.

### Beads height and text scale round-trip

Beads board height and text scale survive the window record alongside board and lane pins.

The non-default per-workspace heights and window-wide text-scale step occupy bare keys before `restore_rect`. Two distinct heights and scale step 6 survive TOML exactly; a pre-field record restores 197px and default scale through `serde(default)`.

### A placement move restates the window's size

The `_NET_MOVERESIZE_WINDOW` payload marks x, y, width and height all present, carries `StaticGravity`, and repeats the window's current size in its size words instead of zeroing them.

This is the whole of the 1×1 outage: with only the position bits set, Mutter reconstructed the size through `WM_NORMAL_HINTS`, where GPUI publishes a maximum and no base or minimum, and collapsed every restored window with a saved position to 1×1 — mapped, in the taskbar, invisible. The test asserts on the decoded bit fields rather than the literal constant so the flags cannot be silently narrowed back.

### A negative placement survives the payload

A window restored onto a monitor left of the origin keeps its negative coordinates through the payload's unsigned words, read back as the two's-complement pattern EWMH specifies.

Position words are `u32` on the wire while the record holds `i32`, so the conversion is where a monitor at a negative offset would quietly become a window near `u32::MAX`.

### A window off the layout is clamped back onto it

A record whose monitor is gone — 3840×2160 at `x = 3840`, with only a 1920×1053 work area left — comes back inside that work area at its size, rather than at the window manager's default placement in a size the screen cannot hold.

The clamped record also adopts the name of the monitor it was moved onto, so the post-move landing check reads the deliberate move as success instead of warning that the window manager chose the wrong screen, and a maximized record's pre-maximize `restore_rect` is clamped alongside it, because that is the rect the placement move aims at and the one the window returns to when it is unmaximized.

### A reachable window is left where it is

A rect that still touches a work area is returned untouched — position, size, and monitor name — including one deliberately spanning two monitors, which is clamped against the union of the areas it touches rather than into either monitor alone.

This is what keeps clamping from becoming the regression the old gate caused in reverse: a window already on screen never moves, so pre-upgrade nil-UUID records keep their placement and side-by-side windows do not re-open stacked. An empty connected-monitor list (macOS, pure Wayland, no RandR) is unverifiable, so even an absurd rect survives it.

### The virtual desktop round-trips

A capture handed the window manager's `_NET_WM_DESKTOP` stores it, and it survives TOML serialization, deserialization, and the layout clamp unchanged — including EWMH's `0xFFFFFFFF`, so a window pinned to all desktops comes back pinned.

A record written before the field existed, and a window manager that publishes no desktop at all, both deserialize to `None`, which the restore reads as "nothing to re-assert" and leaves the window on the current desktop.

## X11 focus guard

Unit tests for , the pure reactivation state machine backing the ported X11 focus guard, proving the suppression semantics that the visual E2E exercises against the live `_NET_ACTIVE_WINDOW`.

### Inactive window suppresses input

 suppresses keyboard input whenever our window is not the active window (a compositor overlay is up).

### Reactivation debounce suppresses stray keys

After an inactive→active transition, `observe` keeps suppressing for  so a stray keystroke that arrives as the overlay closes is caught, then resumes passing input once the window elapses.

### Steady active window allows input

A window that has been continuously active is never suppressed by `observe`.

### Genuine focus event clears debounce

 drops the debounce on a real focus event (which overlays never send), so input flows immediately after a genuine refocus.

### Only confirmed activation repairs lifecycle

The repair predicate accepts only a positive EWMH observation while lifecycle remains inactive; inactive, unknown, and already-active states stay unchanged.

### Poll transition arms debounce

 arms the debounce when the periodic poll observes the inactive→active transition, so a key seen just afterward is still suppressed.

## Server lifecycle

Unit tests for , the pure staleness decision behind the ported local-server refresh path, proving path drift and rebuild detection without a live socket.

### Path drift marks server stale

A running server whose executable path differs from the installed binary is reported stale so the caller refreshes it.

### Newer installed binary marks server stale

A running server that started before the installed binary's modification time is reported stale (an in-place rebuild landed).

### Manual DMG inode change marks server stale

The installed-file timestamp probe takes the later modification and inode-change time, so a Finder replacement is detectable even when the copied release binary preserves an older modification time.

### Launchd marker detects bundle replacement

A serving marker whose recorded device/inode differs from the installed server is stale even when both paths and timestamps compare equal; missing legacy identity remains on the timestamp fallback.

### Matching fresh server is not stale

A running server at the same path that started after the installed binary's modification time is not stale.

### Unknown timestamps are not stale

When neither the process start time nor the installed modification time is known, the server is treated as fresh rather than force-refreshed.

### Unknown launchd slot fails closed

A command-line slot wins over the PID marker, a PID marker fills missing command metadata, and only an observed legacy no-slot command maps to primary; completely unreadable metadata cannot select a service to unregister.

### Cold restart requirement is typed

The local connection error carries a boolean cold-restart requirement separately from its display text, allowing the UI to raise approval without parsing an error string or misclassifying ordinary startup failures.

### Deferred restart signals only surviving clients

The stopper signals only the tracked client PIDs that are still alive, so a client that already flushed and exited, or a zombie, is never signalled.

### Graceful shutdown waits for every hosted window

The process-wide shutdown coordinator counts terminal views, treats the first flushed view as incomplete when another remains, and exits only after the final view has independently persisted its recovery state.

### Launchd plist pins a baseline PATH

The generated LaunchAgent plist carries an `EnvironmentVariables` PATH that leads with both Homebrew prefixes, so a launchd-started server hands PTY sessions more than the bare system PATH.

### Dist plist matches the generated plist

Both static primary/alternate plists shipped for packaging stay byte-identical to the shared generator, so their labels, `BundleProgram`, managed arguments, and baseline PATH cannot drift.

### macOS peer PID drives stale refresh

The macOS socket probe reads `LOCAL_PEERPID`, allowing a connected client to identify the actual server process and refresh a stale app-bundle binary instead of silently accepting it.

### Missing socket is named as no server

 reports an absent socket file as "no scribe-server is running for this user" rather than as a stale one, because nothing was left behind to clean up.

### Refused socket is named as stale

A socket file that exists but refuses connections is reported as a stale socket left by a server that exited without unlinking it — the case that otherwise surfaces as a bare "connection refused".

### Other connect failures keep the OS error

Permission denied gets its own sentence, and any other `io::Error` is passed through verbatim so an unanticipated failure is not mislabelled as one of the two known shapes.

### Deferred restart mode bypasses the UI

The `--finish-update-restart` argument selects the detached helper before GPUI or IPC startup, while ordinary and restore-child launches remain on the interactive path.

### Client relaunch relay payload is typed

The one-shot relay parses an optional old-server PID plus start-time-qualified client identities and rejects malformed fields before it can wait, signal, or launch anything.

### A peer cannot quit or update the host

`QuitAll`, `TriggerUpdate` and `DismissUpdate` are app lifecycle requests, which the remote-access table classes as local-only so the dispatcher drops them on a remote connection.

A window request such as `ListWindows` is not one. `QuitAll` is also no longer a transient first frame, so quitting is reachable only from an established local window ([[server#Server#Updater#Updates stay on the owning machine]]).

### A peer cannot answer the host's approval prompt

A `LanApprovalDecision` dispatched on a remote connection leaves the pending approval unresolved; the same frame on a local connection resolves it.

### A remote desktop's reach is a pinned table

One sample of every `ClientMessage` variant is classified, and the local-only and peer sets must equal two literal name lists, so a change to what a remote desktop can have dispatched shows up as a diff to those lists.

### Agent requests are a transient local action

An `AgentRequest` first frame uses the bounded local transient pool and never registers a fake window, while remote transports still reject non-`Hello` first frames.

### The settings keystore probe registers no window

An `EnvPreflight` first frame is a transient action: it is answered with one `EnvPreflightResult` and leaves `window_shares` empty.

`a_first_frame_config_reload_re_reads_the_file_and_registers_no_window` holds a `ConfigReloaded` first frame to the same rule: the file is re-read, no window comes back and `window_shares` stays empty, so the connection is never detached from a window and its closing cannot quit the settings window.

The settings window sends the probe on a fresh socket with no `Hello`. It used to fall through to the legacy no-`Hello` claim, which registered a single-controller window for as long as the keystore took to answer. The test stubs the keystore probe so it never touches the runner's real secret store.

### Deferred restart uses the installed bundle

A helper launched by a process still owned by `Scribe.app.prev` resolves the executable in `Scribe.app`, preventing an approved fallback from registering the removed predecessor bundle's agents.

### Relaunch finds the app bundle

The replacement client's executable maps to its enclosing `.app` only when it sits in `Contents/MacOS`, so macOS relaunches go through LaunchServices and a development binary outside a bundle is still spawned directly.

### Deferred restart helper excludes itself

The helper takes a per-install advisory lock and removes its own PID from the client process set it waits on, so duplicate approvals collapse to one restart owner and the owner cannot deadlock waiting for itself to exit.

### Zombie clients do not block relaunch

Zombie process states count as exited because their tasks are already gone and cannot respond to signals, preventing an unreaped desktop child from blocking the replacement client.

### Cold restart runs its steps in one order

[[crates/scribe-client/src/server_lifecycle.rs#cold_restart]] against a fake [[crates/scribe-client/src/server_lifecycle.rs#ColdRestartHost]]: stop the service, terminate each server, look again, clear the runtime files, start, wait for readiness.

Neither platform's real sequence can run in a test (no systemd or launchd in CI or in the E2E containers), so the order lives in one function a recording host can observe.

### Cold restart keeps the sockets of a surviving server

A server still listed after termination ends the restart with an error naming it, before the sockets are cleared or the service is started.

A survivor still holds the singleton lock and its sessions. This was the macOS rule only; Linux removed both sockets regardless.

### Cold restart stops at the first failed step

A failure in stopping the service, terminating a server, clearing the runtime files or starting the service is returned as is, and no later step runs.

### A signal names exactly one process

[[crates/scribe-client/src/server_lifecycle.rs#signal_process]] refuses PID 0, which would address the caller's whole process group, and reports this process as alive.

### Terminating a process ends it with SIGTERM

[[crates/scribe-client/src/server_lifecycle.rs#terminate_pid]] on a real child: the child dies of SIGTERM without waiting out the escalation window, and terminating it again once it is gone is a success.

### Servers are found by their executable

The Linux cold restart lists servers by `/proc/PID/exe`, including the ` (deleted)` form an upgraded package leaves, and never a longer or shorter path such as `scribe-dev` beside `scribe-dev-server`.

A live child is found by its own executable and by no other path, which is the property that keeps an editor or debugger opened on the binary from being signalled or from blocking the restart as a survivor.

### Postinst gives a client the same time to exit

Reads `CLIENT_STOP_WAIT_ATTEMPTS` out of `dist/debian/postinst` and requires that many 0.2 s polls to equal [[crates/scribe-client/src/server_lifecycle.rs#CLIENT_EXIT_TIMEOUT]].

SIGTERM makes each window flush its restore state, so both stoppers must give that flush the same time; the shell copy gave one second until this pin existed (see [[server#Server#Updater#Update and restart policy by platform]]).

### Restart failure still relaunches the client

The recovery wrapper invokes the replacement client even when the destructive server restart returns an error, so approval cannot leave every UI process closed with no recovery surface.

### Stopping clients finds remote windows by environment

Two stand-in clients run, one launched with `SCRIBE_LAN_DIAL`, and only that one is reported as a remote window with its dial target intact.

The stand-in is the test binary itself, because macOS hides the environment of Apple's platform binaries such as `sleep`. This is the read that [[server#Server#Updater#macOS Hot-Reload#Remote windows reopen after an update]] depends on, exercised against a live process on both macOS and Linux.

## Server handoff

Unit coverage for the socket takeover an upgrade receiver performs against the still-serving old server, proving the mechanism over a real bound socket without a live handoff peer.

### Upgrade takeover replaces a live socket

Upgrade mode clears stale staging, stages without a singleton lock via [[crates/scribe-server/src/ipc_server.rs#acquire_server_socket]], then atomically publishes the new listener. New connections reach only the successor and no staging socket remains.

The reader tests in [[crates/scribe-server/src/handoff_tests.rs]] leave bytes ready as a pending reader's pause expires. Only the successor may read those bytes. A late session whose reader settles a title and directory report must carry both in the snapshot.

The sender timeout test in [[crates/scribe-server/src/handoff_tests.rs]] stops a peer after publication and before the ACK. The original listener must accept a fresh connection and its PTY reader resume before the peer is released. A late ACK must fail and late cleanup must leave the next successful publication alone.

A socket-pair test lets the receiver send a complete ACK, then closes the sender without reading it and rolls back. The receiver must reject the stale listener both while the sender holds a scratch singleton lock and after it releases the lock. Connections still reach the original listener. When nothing was rolled back, a predecessor that is slow to release the lock only delays the receiver, which then owns it.

With a legacy sender, the receiver still has its rollback link when another listener replaces it. Its late rollback must leave the newer listener accepting connections. A separate test forces the sender’s rollback rename to fail, clears the obstruction, and verifies the receiver can still restore the original listener.

### Environment identity survives handoff

Named serialization, restore, activation, and re-export preserve each session's environment window and envelope ids so the successor can delete the original envelope on clean close.

### Crash dump re-encodes only changed sessions

The dump's collector returns the same shared replay for an unchanged session, even while that session's `Term` lock is held by someone else, and a new one after output or a resize.

The resize case checks that the attach cursor did not move, since a resize may only move the revision. A handoff collection taken beside a filled cache still encodes its own replay, and a session that left the registry leaves the cache too. See [[server#Server#Crash Recovery Dump#Dirty tracking and cadence]].

### Golden payloads still decode

Committed handoff payloads decode with the current types, pass the version gate, and lose no key or value when written back.

[[crates/scribe-server/src/handoff_golden_tests.rs]] holds one fixture per handoff version under `crates/scribe-server/tests/fixtures/handoff/`, written once by an ignored generator from a deterministic state: fixed ids, six sessions with every optional field present and one with every optional field absent, every AI state and provider, each paused-framer state produced by driving real Kitty and Sixel bytes through the image ingress, every CI rollup, and every transfer and move outcome. The round-trip tests elsewhere encode and decode with one build, so a rename in a nested protocol, AI-state, CI or image type moves sender and receiver together; these bytes do not move.

Decoding alone is not enough, because almost every handoff field is `#[serde(default)]` and a renamed one still decodes — as its default. The test therefore re-encodes what it decoded and compares the two as untyped MessagePack: a key the current types add is fine, a key or value they drop fails. Landmark tests then compare literals, restore the first session's replay into a fresh terminal, and stage each carried image state onto a fresh session.

Fixtures are appended when the handoff version is bumped and never regenerated; the generator refuses to overwrite one. A failure is a wire break that needs a compat shim or a version bump. `v8.msgpack` was written by the tree that added the test rather than by the first v8 release, so it pins the encoding from that point on.

## macOS updater bundle swap

Unit tests for [[crates/scribe-server/src/updater/macos_install.rs#swap_bundle_from_dmg]], the mount-and-replace step of the macOS install, driven through a fake host so the mount lifecycle and rollback ordering are proven without a DMG.

The module is compiled on macOS and in test builds, so these run on Linux CI even though the install path they describe only executes on macOS — the platform gap that let the original mount-point defect ship unnoticed.

### Attach pins the mount point

The attach argv passes `-mountpoint` with the caller's directory, proving the mount location is chosen rather than recovered by parsing `hdiutil` output.

### Detach targets the pinned mount point

The detach argv releases the same caller-owned path the attach pinned, so cleanup cannot target the wrong volume.

### Successful swap releases the mount

A swap that completes still detaches, and detach is the final effect, so the happy path leaves no mounted volume behind.

### Copy failure releases the mount

A failing `ditto` still detaches. This is the regression that matters: the original code detached only after a successful copy, so every earlier error path leaked a mounted volume.

### Copy failure restores the backup

When the copy fails after the installed bundle was moved aside, the `.app.prev` backup is renamed back so the machine keeps a working install.

### Attach failure leaves the install untouched

When the volume never mounts, the installed bundle is not touched: no move-aside, no copy, no rollback rename.

### Attach failure releases a partially attached image

`hdiutil attach` can attach an image's devices and then fail at the mount step, so a failed attach still runs the image teardown rather than assuming it was a no-op.

Observed live during this work: one failed attach left `/dev/disk6` and `/dev/disk7` attached with no mount point.

### Failed detach falls back to releasing the image

When detaching by mount point fails, the whole-image teardown runs as a fallback, so a busy or unmountable volume cannot leave the attachment outliving the install.

### Teardown targets only the requested image

`attached_devices_for` returns the whole-disk node for the image whose `image-path` matches, and ignores every other attached image.

### Teardown skips an image with no devices

An image entry carrying no `system-entities` yields nothing to detach instead of erroring.

### Unreadable hdiutil output yields no devices

Output that will not parse degrades to an empty device list, because a cleanup failure must never mask the install failure that triggered it.

### Stale backup is discarded before the swap

An `.app.prev` left by an earlier failed update is removed before the move-aside, so the rename cannot collide with it.

### Fresh install reports no backup

When there is no installed bundle to move aside, the outcome reports no backup, which tells the caller to treat every binary as changed.

### Fresh install failure skips rollback

A copy failure with no backup on disk attempts no restore, so a fresh install cannot rename a bundle that was never moved.

## macOS updater handoff command

Unit tests for the executable and slot selection used after the updater swaps the app bundle, proving registration comes from the replacement app and never targets the active job.

### Uses the replacement bundle registrar

The one-shot client registrar resolves inside the newly copied app rather than through the predecessor's `current_exe()`, which may name the moved-aside bundle and cannot register its replacement's agents.

### Alternates launchd slots

Legacy servers map to primary, managed servers keep their slot, and the registrar derives the opposite job from the active slot. Both plist paths and the typed client-relay argument belong to this contract.

## macOS launchd lifecycle

Pure contract tests keep warm replacements under launchd while preventing destructive activation.

### Warm replacements alternate services

Primary and alternate have distinct service labels and each selects the other as its warm successor, allowing both launchd-owned processes to overlap.

### Bundled agents request managed handoff

Generated agents use `BundleProgram` and fixed `--upgrade --launchd-slot` arguments. The registration command names the active slot, ensuring the Service Management layer can only unregister and re-register its opposite.

### Bundled agents run the server unthrottled

Both generated agents declare `ProcessType` `Interactive`. Every shell is a child of the launchd job and inherits its type, so `Background` ran each tab's programs at scheduler priority 4 instead of 31.

### Readiness marker preserves binary identity

The active-slot parser accepts new PID/slot/device/inode records and legacy PID/slot records, while rejecting partial identities so bundle replacement checks never trust ambiguous metadata.

## macOS bundle swap contract

Integration tests in `crates/scribe-server/tests/macos_dmg_contract.rs` that drive the production `SystemHost` through real `hdiutil` and `ditto` against a real disk image.

Every defect this feature has shipped was a runtime one — a flag contradicting a parse, a `/Volumes` name collision, a leaked attachment — and none were reachable by a lint or a unit test over pure functions. Hermetic: the tests build their own image, install into a temp directory, and never touch `/Applications` or a live server. They deliberately avoid `install_update`, whose restart tail manages launchd and live client processes.

### Swap installs the bundle with /Volumes occupied

A decoy image with the same volume name is mounted first, so `/Volumes/Scribe` is taken — the state that made the shipped parser read back `1`.

The swap must still install the right bundle at the pinned mount point and leave nothing attached. Removing `-mountpoint` from the attach argv fails this test.

### Copy failure restores the bundle and detaches

Pointing the swap at a bundle name absent from the image makes the real `ditto` fail, proving against real tools that the moved-aside bundle is restored and the image is still released.

## Post-upgrade announcement

Unit tests for [[crates/scribe-server/src/updater/post_upgrade.rs#UpgradeAnnouncement]] and [[crates/scribe-server/src/updater/post_upgrade.rs#orphaned_stage_dirs]], the two duties a surviving server inherits from the predecessor it replaced.

A macOS hot reload exits the old server inside `install_update`, so it can neither broadcast a terminal `UpdateProgress` nor drop its staging directory. Every established updater assigns both to the survivor.

### Announces to a client reconnecting after the handoff

A client that reconnects moments after the handoff is told the update completed, because the process that would otherwise have said so no longer exists.

### Stops announcing once the window closes

The announcement expires, so a window opened long afterwards is never told about an upgrade it did not witness.

### Orphaned staging dirs are identified by prefix

Only `update-*` directories are reaped. Any that exist at startup are orphaned by definition, since an update is driven by a live server and this process has not started one.

### Sockets are never reaped

The reaper leaves `server.sock`, `handoff.sock`, and lock files alone — deleting a live socket would strand every connected client.

### The reaper leaves the updater's flag files alone

[[crates/scribe-server/src/updater/post_upgrade.rs#reap_orphaned_stages]] removes an `update-*` directory and leaves `update-defer-cold-restart`, `update-restart-required` and `update-takeover-unconfirmed` in place.

Those are the Linux updater's flag files and share the prefix and the directory. The reaper used to try each as a tree, which failed with a warning on every in-app upgrade.

### The status file names the phase and the owning process

[[crates/scribe-server/src/updater/post_upgrade.rs#write_upgrade_status]] writes exactly `<phase> <pid>` for a normal upgrade and a later phase replaces the earlier one.

Debian `postinst` parses that line with `read -r phase pid detail`, so the words and the field order are a compatibility surface (see [[server#Server#Handoff#Installer status file]]).

### The phases are published in the order the installer relies on

An [[crates/scribe-server/src/updater/post_upgrade.rs#InstallerStatus]] on a scratch directory writes `committing`, `committed`, then `ready`, and writes nothing for a process that acknowledged no handoff. Restoring two of three sessions writes `ready <pid> partial 2/3` instead of bare readiness.

### An ACK is never on the wire without its marker

[[crates/scribe-server/src/handoff.rs#acknowledge_handoff]] over a socket pair: a peer that reads the ACK and then the status file finds `committing` or `committed`, never nothing, and the file reads `committed` once the call returns.

Making the status destination a directory forces the marker rename to fail. The sender must see EOF without a single ACK byte, and the original listener must still accept new connections.

A competing receiver is refused while the publication lock is held. Once the lock is released, a receiver whose sender has disconnected must still leave the newer PID’s `committed` marker and listener intact.

### A failed ACK never reads as committed

With the receiver’s write half shut down the final peek succeeds, but the ACK fails after publication. The original listener accepts a new connection without sender help, and even a later readiness report leaves `committing` in place.

### A status update leaves nothing but the status file

A leftover from a previous upgrade is replaced, the temp file is renamed away, and the `update-*` staging reaper never claims the status file.

### An unwritable runtime dir is an error, not a panic

The write returns the I/O error. The receiver must abort on a failed `committing` write; only the status updates after the ACK are best-effort.

## GPUI OSC 52 Clipboard Bridge

Unit coverage for the ported host clipboard bridge (): OSC 52 routing, the FR-019 focus gate, primary-selection read/write with AI cleanup, and reply-message construction.

An in-memory `FakeClipboard` stands in for the live arboard handle so per-selection routing runs without a display server; the arboard-backed E2E stays a manual / launch-gate parity item.

### Primary and system selections stay independent

Writes to `ClipboardSelection::Primary` and `ClipboardSelection::Clipboard` land in separate buffers and each reads back its own value, covering the system write/read roundtrip while proving the stronger per-selection routing contract.

### Unavailable backend reports a bridge error

Both  and  collapse a dead backend onto `BridgeError::Unavailable` so the server maps it to an empty OSC 52 reply.

### Focus gate drops only enabled unfocused writes

 returns true only when `focus_gate_writes` is enabled and the window is unfocused, and false for the other three combinations.

### Gated write is a silent no-op

A gated write on an unfocused window returns `Ok(())` without mutating the clipboard, while the same write on a focused window goes through — the FR-019 anti-hijack behavior.

### Read reply wraps the payload

 performs the host read and wraps the value in `ClientMessage::ClipboardBridgeReadReply` under the originating `request_id`.

### Read reply forwards a bridge error

When the backend is unavailable,  still emits a `ClipboardBridgeReadReply` carrying the `Err(BridgeError)` payload rather than dropping the request.

### Prompt response echoes id and decision

 builds `ClientMessage::ClipboardPromptResponse` echoing the prompt's `request_id` and the user's decision.

### Primary read skips empty content

 returns `None` for an absent or empty primary selection so a middle-click paste is skipped, and `Some(text)` when content is present.

### Primary write applies cleanup

 runs the AI copy-cleanup transforms (dedent, unwrap) before writing to the primary selection when cleanup is enabled.

### Primary write is verbatim when cleanup off

 skips empty input entirely and writes the raw text unchanged when cleanup is disabled.

### Bridge starts ungated

 reports no gating until  adopts the `Welcome` capability bit, so a frame arriving before negotiation is refused rather than acted on.

### Parked prompt is taken once

 hands the parked request to the foreground exactly once and reports `None` afterwards, so one server prompt can never raise two modals.

### Bridge jobs drain in arrival order

 returns queued writes and reads in the order the reader saw them and leaves the queue empty, because OSC 52 ordering is what a PTY-side program observes.

### Bridge queue is bounded

Pushing past [[crates/scribe-client/src/clipboard.rs#MAX_PENDING_BRIDGE_JOBS]] drops the oldest job, so an OSC 52 firehose cannot grow the queue without bound between foreground ticks.

A dropped read comes back first on the next drain as a refusal, behind a read the foreground already took and ahead of everything newer.

## GPUI Paste Chunking

Unit coverage for , the split that keeps a paste inside the server's `KeyInput` size limit while the shell still sees one bracketed-paste region.

### Small paste is one frame

A paste that fits the limit becomes a single frame, wrapped in the DEC 2004 markers only when the pane enabled bracketed paste, and empty input yields no frames at all.

### Large paste splits under the limit

A paste larger than  splits into several frames, each within the limit, whose concatenation is the original bytes.

### Markers ride the first and last frame

A large bracketed paste carries the start marker only on the first frame and the end marker only on the last, so exactly one marker pair spans the whole paste.

### Bracketed text cannot close its paste

Text holding end markers, nested ones and U+009B is sent with those control characters blanked when bracketed and byte for byte when not.

## GPUI Notification Dispatcher

Unit coverage for the platform-independent notification dispatcher logic (): the `replaces_id` coalescing state machine and the freedesktop `expire_timeout` mapping.

The zbus transport and click-to-focus wiring are verified by the manual parity checklist.

### Timeout mode maps to expire_timeout

 maps `SystemDefault` to `-1`, `Never` to `0`, and `Custom` to `timeout_secs * 1000` (saturating on overflow).

### Same session reuses replaces_id

Repeated shows for one session reuse the live notification id via  and , keeping exactly one live toast.

### Expired toast reallocation drops stale mapping

When the daemon allocates a fresh id despite a non-zero `replaces` (the prior toast expired), `record_shown` drops the stale reverse mapping so a later click cannot mis-route.

### Session close removes both mappings

 returns and clears the session's id once, then `None` thereafter, leaving no dangling id.

### Daemon closed signal clears mappings

 drops both mappings for a closed notification id and no-ops on an unknown id.

### Shutdown closes every live toast

 enumerates every live id for the shutdown close-all and  empties the state afterward.

## GPUI Notification Gate

Unit coverage for the decision half of desktop notifications (): which AI transitions earn a toast, which focus states suppress one, and the focus-on-activate fallback. The zbus delivery half is proven by the scripted E2E.

### Processing to attention fires once

 fires only on `Processing → attention`: a first observed state does not notify (nothing was processing before it) and sitting in the same attention state is not a new transition.

### Non-attention states never fire

`Processing` and `Error` are not attention states, so reaching them never produces a payload even under `NotifyCondition::Always`, while the following `Processing → PermissionPrompt` cycle still does.

`WaitingForBackground` never fires either: a run parked on background work stays silent, and only the wake-up turn's `Processing → IdlePrompt` does.

### Disabled notifications never fire

With `enabled = false` the tracker still folds every transition in but produces no payload, so re-enabling it mid-session picks the state machine up where it left off instead of needing a fresh `Processing` cycle to re-seed.

### Focus conditions gate delivery

 reproduces the winit gate over : `when_unfocused` suppresses any focused window, `when_unfocused_or_background_tab` suppresses only the focused foreground pane, and `always` suppresses nothing.

### Pending focus is consumed once

 yields the recently notified session exactly once, and  clears it so an exited session cannot be focused by a late activation.

### State labels name the attention state

 maps the three attention states onto "Ready", "Waiting for input" and "Permission required", and degrades any other state to a generic "Attention" rather than failing to build a summary.

## GPUI Perf A/B Gate

The launch-blocking performance comparison for the GPUI client rebuild. The `tools/perf-ab-rig/run-perf-ab.sh` rig drives all five Clarification-Q3 metrics on both clients and writes a per-metric pass/fail report.

The five metrics and thresholds are: startup-to-first-frame (no worse than the old client end-to-end, median of 3 samples per client, also gating splash deletion — re-scoped 2026-07-24 from the original `<= 500 ms` absolute budget, see the spec's "Q3 re-scope": the 190 ms figure the absolute budget was anchored to was the old client's phase-scoped GPU-init timer, not process-start-to-first-frame, and the GPU bring-up floor alone exceeds 500 ms on the reference host; amended 2026-07-25 with an absolute `<= 150 ms` cap on Scribe-attributable startup, the part of the span outside gpui's `cx.open_window`), input latency (no worse than old client), cat-firehose throughput (no worse than old client), memory at 10 tabs (`<= old + 20%`), and scroll (sustained 60 fps with `< 1%` dropped frames). Old-client baselines live in `specs/016-gpui-client-rebuild/perf-baseline.md` as a machine-readable `perf_baseline_<key>=<value>` block that `--record-baseline` rewrites in place; the generated report is `specs/016-gpui-client-rebuild/perf-ab-report.md`. A `--live --startup-only` run scores metric 1 alone without opening tabs or typing keys — the fast loop for the startup perf bead — and `--scroll-only` does the same for metric 5.

The rig has two modes. `assess` (default) generates the current-state report from the committed baseline plus a static capability check without launching any GUI or touching the live server, marking every live-only metric `NOT-MEASURED`. `--live` is the launch-gate mode: it launches each target client on the same machine/session, drives every workload through `xdotool`, and enforces the thresholds; it attaches to the already-running server and never restarts it. The server it attaches to is always the isolated `scribe-dev` one — see .

`--startup-only`, `--latency-only` and `--scroll-only` narrow a live run to one metric so a perf bead can re-measure a fix in a minute rather than paying for every workload; everything they exclude reports `NOT-MEASURED`, so a narrowed run is an iteration loop and never a gate verdict.

### AI tab open latency

The separate `--ai-tab-only --live` mode gates AI-tab launch overhead against a soft 1000 ms budget without adding a sixth metric to the five-result A/B report.

It waits for the seed pane's PTY byte count to become idle before timing, then reuses `open_owned_tab` ownership polling with the `ctrl+alt+c` chord and ends on the first PTY-counter increase from a PATH-first `claude` marker stub. The timed span has no settle delay; the ordinary 1.5 s post-open sleep is skipped. The stub must contain and print `SCRIBE_AI_TAB_PERF_MARKER` immediately, then remain alive until the rig closes the owned session, so a real AI CLI cannot be timed accidentally.

The 2026-08-01 verification ran project-built release binaries under Xvfb and openbox in a disposable, network-disabled container with isolated runtime, home, config, state, data, and cache directories and no host Scribe socket. It measured **587.627 ms**, passing the 1000 ms budget.

The latency workload takes 60 samples rather than the 25 it started with. Both clients land in the 0.2–0.4 ms band once they are measured at the same pipeline stage, and there the median of 25 moved by more than the gate's own 10% allowance between back-to-back runs of the *same* binary (0.260 then 0.366 ms) — enough noise to decide the verdict by itself.

The three comparative metrics are enforced with a 10% run-to-run noise allowance, which is the repeatability of these measurements on a loaded desktop rather than extra headroom. A comparative metric with no committed baseline reads `NO-BASELINE`, and the overall verdict is `INCOMPLETE` unless all five metrics are measured and inside their thresholds; a `FAIL` on any metric fails the gate and reopens the perf bead.

### Startup instrumentation

Startup is gated in two parts because the platform, not the client, owns most of the span: Scribe-attributable startup must be `<= 150 ms` absolute, and total startup-to-first-frame must be no worse than the old client measured the same way.

Both clients report the total through the shared probe's `startup_first_frame_ms`, latched by  on the first painted frame and timed from the probe arm — the first statement of each client's `main` — so the two halves of the A/B are the same measurement rather than two different sub-spans. The rig launches each client cold, waits for that key, and kills it. A binary built before the probe carried that key (the installed old client) falls back to the startup-log method: the wall-clock delta between its first `client startup timing` line and the `init_gpu_and_terminal_done` line. That fallback stops at GPU-ready rather than first paint, so it slightly understates the old client, and the phase-scoped `total_ms` printed on that line — GPU-init only, after config load, the host-stats walk and app construction — is never compared against the GPUI marker; doing exactly that is what produced the unreproducible 190 ms "baseline" the original absolute budget was anchored to.

The GPUI client additionally writes the marker named by `SCRIBE_GPUI_STARTUP_TIMING`.  latches on the first painted frame and writes `first_frame_ms`, `gpu_bringup_ms` and `scribe_startup_ms`, all timed from the `PROCESS_START` origin captured at the top of `main`. The bring-up figure comes from , stamped by the root-view builder that GPUI invokes at the end of `cx.open_window`; that span is wgpu adapter enumeration, device creation and surface configure, and no Scribe code runs inside it. `scribe_startup_ms` is the remainder and is what the absolute half of the gate caps.

On the reference host `cx.open_window` alone costs 610–751 ms and the old client's own `configure_wgpu` costs 464–561 ms, so no client can paint inside 500 ms there. Measured like-for-like through the probe, the old client reaches its first frame in 3401–4682 ms against the GPUI client's 634–780 ms, of which only 24–29 ms is Scribe's own.

### Live mode never drives the stable server

A live run seeds sessions, opens ten tabs, types shell commands into them and types `exit` to close them again, so against the stable install every one of those lands in whatever terminal the developer is actually using.

Scribe derives its whole runtime identity from the running executable's file stem in : a binary named `scribe-dev` resolves to `/run/user/<uid>/scribe-dev/server.sock`, `~/.config/scribe-dev` and `~/.local/state/scribe-dev`, and anything else resolves to the stable slug. There is no environment override, so the rig copies every binary it launches — both clients and the `scribe-test` helper — into its work directory under that name and runs the copies. The copies are byte-identical to the binaries passed in, so the numbers still describe the binaries under test. `--live` reports the dev socket's absence as a blocker rather than falling back.

### Live-run preflight

A `--live` run checks its inputs before it launches anything and aborts with a diagnosis when they cannot produce valid numbers, because both of the ways it used to degrade surfaced as `NO-BASELINE` rather than as a missing prerequisite.

Two conditions are fatal. A client binary that carries no `SCRIBE_PERF_PROBE` string was built without  and can never write a probe report, so every rig wait keyed off that file burns its full timeout; the installed `/usr/bin/scribe-client` is exactly such a binary, which is why the gate command names `target/release/scribe-client`. An unusable `scribe-test` leaves the client with no detached session to attach to, and a client that claims an empty window has no workspace, so both clients refuse to open a tab and every typing workload is unmeasurable.

Neither used to stop the run: the missing helper logged "continuing without a seeded session" and the probe-less binary was only noticed 30 s later as "client … never reached a first frame". Both then reported the input-latency, firehose and memory metrics as `NO-BASELINE`, which reads as "no baselines have been captured yet" rather than "this run was handed inputs it cannot measure" — the misdiagnosis that cost two full gate runs during `scribe-38e.42`.

`--startup-only` is the deliberate exception to the probe check. Metric 1 has a documented fallback to the startup-log method for a binary predating the probe key, and such a run opens no tabs, so it needs neither the probe nor `scribe-test`; a probe-less binary is logged there instead of rejected. An environment that cannot host a client at all — no `DISPLAY`, no `xdotool`, no running server — stays non-fatal and reports `NOT-MEASURED`, because it describes the machine rather than the run's arguments.

### Driving the workloads

Live mode drives both clients with `xdotool`, and three delivery details are load-bearing because getting any of them wrong makes a workload measure nothing at all rather than fail loudly.

Enter is always sent as its own key event: `xdotool type` does not deliver a trailing newline as `Return` to either client, so a command typed with `\n` appended echoes onto the command line and never runs — which silently zeroed the firehose and scroll metrics until the rig started submitting with an explicit `Return`. The scroll workload advances `less` with `space` rather than PageDown for the same class of reason: a synthetic `Next` reaches the client's own `ctrl+Next` next-tab binding but is dropped before the PTY, so it drove no repaint at all. Key delivery also falls back: window-targeted synthetic events are preferred because a stray keystroke cannot then escape into another application, but a toolkit reading keys through XInput2 ignores them, so a new-tab attempt that produces no tab is retried with XTEST and the mode that worked sticks for the run.

Live mode consequently needs a window-managed display. Under a bare `Xvfb` the winit-based old client receives neither delivery mode, and its half of the A/B reports `NOT-MEASURED` rather than a fabricated number.

### The scroll metric measures the renderer, not the rig

Metric 5 is the one absolute threshold, so both clients are measured purely to attribute a failure: a target the old client also misses is a property of the workload, not of the client under test.

The rig had no old-client arm until bead `scribe-38e.91`, and without it a reproducible `29 fps, 14% dropped` reading could not be diagnosed at all.

Adding the arm showed the old client pinned at the same ceiling, and both halves of the shortfall were in the rig. The measurement window is derived from the probe's `uptime_ms` stamps, and the probe rewrites its report only when the client paints or drains PTY bytes — so a snapshot taken after the settle wait carried the stamp from whenever the client last had work, charging that whole idle stretch to the drive. It penalised the client that idles best the most: the GPUI client stops painting entirely and its report went 4.1 s stale, against 0.5 s for the old client, which kept draining bytes. The rig now waits for a report rewrite before opening the window, so both edges name a moment the client was busy.

The second defect was the workload itself. It paged `less` with synthetic `space` events, and each page-forward produces exactly one repaint, so the measured frame rate was the rate at which `xdotool` could deliver keys — 21 ms per key on the reference host regardless of `--repeat-delay`, a ceiling near 47 fps against a 60 fps target. Both clients sat on it at 5-10% of one CPU core. The scroll is now driven by an unpaced writer inside the pane with no keys sent while the window is open, and the GPUI client sustains 60 fps with no dropped frames while the old client reaches 41-51 fps with 6-8% dropped. The threshold needed no re-scoping; `perf-baseline.md` carries the numbers.

### Runtime probe instrumentation

Four of the five metrics are only observable from inside a running client, so both clients link the same probe and the A/B compares identical measurement points rather than two different instrumentations.

 activates only when  (`SCRIBE_PERF_PROBE`) names a report path, so a normal run costs one atomic load per call site and writes nothing.  counts painted frames and scores gap-derived dropped frames,  opens the echo round-trip clock that  closes while also counting drained PTY bytes, and  publishes the client's tab session list and focused session. Memory is the exception: the rig samples `VmRSS` from `/proc` externally, using the probe's session count only to know when 10 tabs are actually open.

The report is a flat `key=value` file rewritten at most every 200 ms with cumulative counters plus an `uptime_ms` stamp, so the rig derives a per-workload number from before/after deltas and the client needs no window bookkeeping. The session list doubles as the rig's safety interlock: a typing workload only runs in a tab the rig opened and watched appear as focused, so it can never type into a pane that was already open.

Both clients call the probe from the same three places, and "the same" is load-bearing down to the pipeline stage. The GPUI client reports frames from  on render, stamps keystrokes in , and counts PTY bytes in `on_pane_output_message` — its IPC read task. The old client reports frames from  on redraw, stamps keystrokes alongside its `ClientCommand::KeyInput` send, and counts PTY bytes in  — its IPC read task.

PTY output is stamped where it enters the client, in the task that reads the frame off the socket, and never at a later stage. Stamping the two clients at different stages does not merely add a constant; it compares two different quantities. The old client used to count bytes on its UI thread, in `handle_stream_user_event`, three hops downstream of the read task: read task, `EventLoopProxy::send_event`, winit's user-event queue, then the redraw loop. Behind that unbounded queue the probe measures the UI thread's backlog rather than the server round trip, and both probe-derived comparative metrics were corrupted by it in opposite directions. The firehose scored the old client at 0.232 MiB/s against the GPUI client's 17.623 MiB/s, because 32 MiB of `cat` output reached the UI thread far slower than it reached the socket. Input latency scored the old client at 0.032 ms against the GPUI client's 0.209 ms — *faster than a bare local socketpair round trip on the same host*, which is the tell — because with a backlog standing in the queue the next `handle_stream_user_event` after a keystroke was an already-queued stale payload, so the sample timed one event-loop turn instead of a key-to-echo trip. That 6.5x "regression" (bead `scribe-38e.92`) was the measurement, not the client.

The pairing is also session-scoped:  records which session the keystroke was routed to and  closes the clock only for output on that session, so a chatty background pane cannot fabricate a round trip. Bytes are still counted for every session, because the firehose metric is about total drain rate. An unmatched keystroke holds the slot for at most ; past that the next keystroke re-arms the clock, so an echo that never arrives cannot silently zero the sample count for the rest of the run.

#### Frame gaps score missed 60 fps slots

A gap between painted frames is converted into the number of 60 fps slots it skipped, so a stall during a driven scroll is charged against the `< 1%` dropped-frame budget rather than being invisible.

#### Idle gaps are not dropped frames

A client sitting idle between workloads paints nothing, and without a ceiling every pause would be scored as thousands of drops, so gaps past the idle threshold count as zero missed frames.

#### Latency statistics summarise samples

The report carries the median and mean of the echo round-trip samples, including the empty-sample and even-length cases, because the gate compares medians across clients.

#### Report renders every rig key

The rig parses the report by key, so serialisation must emit every key it reads — counters, uptime, latency statistics, session list and focused session — in the exact `key=value` shape.

The report assertion includes content preparations, row preparations, cache-eligible mounts and terminal overlay paints, alongside the existing root frame count. These counters are absent from normal execution unless the existing probe is enabled.

#### Probe stays inert without the env var

With `SCRIBE_PERF_PROBE` unset every entry point must be a no-op that neither writes a file nor panics, since both clients call them on every frame and every keystroke in normal use.

#### Counters pair input with its echo

A keystroke sent while another is still unmatched must not restart the clock, so each recorded latency is an unambiguous key-to-echo pair and the byte counter accumulates independently.

#### Another pane's output is not an echo

Output arriving for a session other than the one the keystroke was routed to counts toward drained bytes but must leave the echo clock running, so a background pane draining output cannot fabricate a round trip far shorter than the real one.

#### An echo that never comes releases the clock

A keystroke whose echo never arrives must not hold the pairing slot for the rest of the run, so once it ages past the pending-input TTL the next keystroke re-arms the clock instead of going unmeasured.

#### First frame latches the startup span

The startup metric is reported by a probe the rig reads long after launch, so the first painted frame must latch the span once and every later frame must leave it alone; before any frame the report omits the key entirely rather than claiming a zero.

## GPUI Client Headless Suites

The `#[gpui::test]` and golden suites in `scribe-client` are the primary correctness oracle for client-internal *logic*. They need no display server, and each landed suite maps to the `parity-inventory.md` row whose logic it exercises.

**A headless suite does not satisfy a parity row.** It proves the module behaves correctly when constructed; it says nothing about whether the running client ever constructs it. The 016 reachability audit found 113 of 164 user-facing parity rows unreachable while their suites were green, so `parity-inventory.md` now carries a mandatory "Reachable from" column and retains `gpui-test` as the row-level method only for the nine removed-configuration-key rows. Read the map below as *logic coverage*; the row's own verification method and reachable-from symbol live in the inventory and are authoritative.

**Nor does a reachable row set prove parity unless the rows are the requirements.** A requirement with no row is scored by no oracle at all, which is how nine spec requirements stayed invisible through both gates until 2026-07-27. The inventory's row set was then derived from `spec.md`'s requirement register, and `tools/check-parity-inventory.sh` enforced the derivation until the gate passed and the check was retired; see [[architecture#Build Tooling#Parity Inventory Gate]].

These suites run under `just test` (and the `Dockerfile.func` image's Rust toolchain). This section consolidates the headless coverage the `gpui-client-rebuild` epic (`scribe-38e`) accumulates, and the coverage frontier lists the parity rows whose suites unblock as their feature beads land.

| Headless suite | Spec section | Parity-inventory row(s) whose logic it covers |
| --- | --- | --- |
| Pane tree entity ops | | Input/keybinding "Pane layout" |
| Pane split-tree logic | | Input/keybinding "Pane layout" |
| Workspace tree entity ops | | `CreateWorkspace`, `MoveSession`, `ReportWorkspaceTree` |
| Input byte encoder golden | | `KeyInput`, Terminal shortcuts |
| Keybindings dispatch | | Pane/Workspace/Tab/Navigation/View keybinding actions |
| Config load with removed keys | | "Removed configuration keys" rows |
| Config live reload | | `ConfigReloaded` live reload |
| Window chrome geometry | | Rendering/window status-bar and prompt-bar chrome |
| Window opacity | | Rendering/window `appearance.opacity` |
| Update surfaces | | `UpdateAvailable`, `UpdateProgress`, `TriggerUpdate`, `DismissUpdate` |
| Cell-accurate paint path | | Box drawing, Font fallback, Ligatures |
| Find overlay | | `SearchRequest`, `SearchResults`, `find` keybinding |
| URL/OSC8 detection | | hover/status-bar preview/open surface |
| IPC bridge ordering | | Executor-model ordering risk |
| Remote connect picker | | `ListRemotePeers`, `ListLanPeers`, `RemotePeerList` remote connect picker |
| Remote handshake | | dial-env spawn grammar |
| Lost control banner | | `WindowTakenOver` displaced-client reclaim |
| LAN device approval | | `LanApprovalRequest`/`LanApprovalDecision` prompt |
| LAN chrome | | `LanApprovalRequest`, `LanPeerList`, `LanEnv` shared state |
| LAN dial preamble | | `LanHello`, `LanApprovalPending`, `LanApprovalResult` |
| Remote chrome | | `RemoteEnv`, `RemotePeerList`, `WindowTakenOver`, `RunAction` shared state |
| Window sharing | | `ShareRoster`, `ShareEnded` |
| Local share join | | `Hello` window claim (harness plumbing, no parity row) |
| Pane dividers | | "Pane divider drag-resize" chrome |
| Focus borders | | "Focused pane/workspace border" chrome |
| Split-scroll | | "Split-scroll live-bottom pin" AI-pane chrome |
| Terminal viewport | | `scroll_up`/`scroll_down`/`scroll_top`/`scroll_bottom`, vi mode, smart selection reachability |
| Font zoom | | "Zoom in/out/reset" View keybinding actions |
| Mouse reporting | | "Mouse reporting (X10/SGR-1006, modes 1000/1002/1003)", mouse-wheel scrolling |
| OSC 52 clipboard bridge | | `ClipboardPromptResponse`, `ClipboardBridgeReadReply`, `ClipboardBridgeWrite`, `ClipboardBridgeReadRequest` OSC 52 bridge |
| Notification dispatcher | | Notification `replaces_id` coalescing + click-to-focus |
| Terminal chrome metadata | | `CwdChanged`, `GitBranch`, `EnvStatus`, `SessionContextChanged`, `WorkspaceNamed` status-bar segments |
| CI run bar | [[test#GPUI CI Run Bar]] | `CiRunState`, `DismissCiRun`, workspace-region chrome |
| Flow layout and paint-path guard | [[test#GPUI Client Headless Suites#Flow layout and paint-path guard]] | `RequestBeadsEpicGraph`, `BeadsEpicGraph`, `IssueFocused` Flow strip |

### Refused restore claim decision

The `Welcome` assignment drops a refused restore claim before `SessionList`, while matching claims still wait for the cold-versus-warm replay decision.

### Coverage frontier

Testing-Strategy suites not yet consolidated are blocked on their feature beads landing in `scribe-38e`. Each is tracked here against the parity row whose logic it will cover.

Completing this frontier closes the headless oracle, which is a prerequisite for the launch-gate bead (`scribe-38e.42`) but not its metric — that is the reachable-row count in `parity-inventory.md`.

Pending headless suites and the parity rows they will satisfy:

- Selection model (cell/word/line, WRAPLINE) — terminal selection surface.
- Sync-frame queueing + 150 ms expiry — CSI-2026 burst preservation.
- Replay application — `SessionReplay` reconnect restore.
- Reconnect topology rebuild — `WorkspaceInfo` layout restore beyond the existing  `from_tree` path.
- Degraded/failure paths — server-down at launch, socket vanish mid-session, adoption failure, replay decode failure (pane error state, no crash), reconnect retry/timeout.

### Hot-reconnect adoption lowering

Unit coverage for the wire→layout lowering `PaneShell::adopt_server_tree` performs when a fresh window rebuilds its regions from the server's persisted workspace tree.

A side-by-side (`Horizontal`) two-region wire tree with live sessions prunes to itself and lowers through `WindowLayout::from_tree` to regions sharing y and splitting the width — pinning the orientation convention (`Horizontal` = side-by-side, `Vertical` = stacked) across the report→persist→adopt round trip so a reconnect can never transpose the window layout.

### Atomic tab-subtree region transfer

Focused client/server tests cover atomic top↔lower tab-subtree moves without starting a live Scribe process.

`TabSessions` proves the authoritative root re-file uses the shared departure clamp while pane sessions stay out of the strip; `PaneShell` adopts the resulting two-region tree with exact tab order, pane split, active indices, and focused child session. The painted-tab store pins destination insertion at painted tab midpoints, so a pointer over the workspace pill lands at the front of its bar.

Server manager tests move a split-bearing tab top→lower and lower→top, preserve inactive-region selection, collapse an emptied source only after commit, and serialize/restore the committed tree and workspace membership through handoff. IPC transaction tests prove live PTY routes and attachments remain intact, the window receives one full `SessionList`, and typed/handoff refusals leave serialized manager/live state unchanged. The named MessagePack fixture freezes the additive `MoveTab` operation under the existing `workspace_move` capability.

### Lower regions reserve their tab bar

Unit coverage for the shared lower-region content-rect rule at a live 80px tab-row height.

A top-row region keeps its full rect, a stacked region cedes the supplied height, and a region shorter than the bar clamps instead of going negative. Every pane-geometry consumer (`placements`, `dividers`, directional focus, CI/board offsets) receives that same resolved height, so paint and hit tests agree.

### Drops land between painted tab centres

A drop's insertion index counts the bar's painted tab centres left of the pointer, an empty bar takes index 0, and an open landing gap is subtracted from the tabs it pushed right, so the gap a drop opens cannot move the drop.

### A drop lands on its painted gap

A released tab lands on its open gap's painted left edge, or on the painted boundary between tabs before any gap has painted, and a bar nothing has painted in has no landing. Starting a frame forgets tabs that left every bar and clears every gap.

### A pinned board is its region's top card

Unit coverage for a pinned board's card: inset one pane card margin from its region's sides and top, at the stored height.

It reserves that height plus the margin, so the panes below start exactly one margin under it. In a short stacked region the margin comes out of the board, never the three-line terminal reservation.

### A pinned board joins its tab and panes

The open tab's bridge lands on the board card, the region's top card, and not on the panes under it.

The divider below the board spans its width over the gap and the panes' top border, squaring both outer pane corners of a side-by-side split, and is withheld when the panes do not start one margin below the board.

### The divider rule runs through the grip

The rule across a pinned board's divider band spans the board's width, is one border wide, and sits on the band's fourth row, the centre row of the pill painted over it. Its colour is the tab edge's lighter shade, same alpha.

### A pinned board's whole divider grabs

A press anywhere on a pinned board's divider band, from its floor down through the gap and the panes' top border, starts a resize, while a hovered-open board keeps the divider tolerance either side of its bottom edge.

### A pinned board reserves only its own region

Unit coverage for the second reservation the region content rect carries: a pinned Beads board takes its strip from the top of its own region, stacking below a lower region's tab bar.

The strip keeps its region's x and width, and clamps rather than going negative in a region shorter than the board. Its reserved-height helper subtracts three terminal lines before clamping a stored height, so a tall restored board in a short stacked region cannot starve the PTY; widening the region restores the untouched height preference.

Pinning it here is what keeps the board a region citizen. The band it replaced spanned the window, so pinning a board in one region pushed every other region's panes down and shrank PTYs that had nothing to do with it.

### Named font families

A source guard fails if any client surface asks GPUI for a CSS generic family such as `monospace` or `sans-serif`, which its cosmic-text backend cannot resolve.

The request never errors: GPUI walks its fallback stack and paints whatever
face it finds first. That silently cost the Beads board, panel, and Flow their
data face (scribe-xdhm), then the settings window's key caps, paths, and
release-note code, the prompt bar, and the board's zoom glyphs (scribe-o9r8),
the same way the status bar and CI bar once had. The guard walks every source
file in the client crate for the literal calls, since no rendered assertion
can tell a fallback face from a requested one, and asserts it walked the real
tree. The rules it pins are
[[client#Client#Beads Board CLI Data Source#Board interaction and issue detail]]
and [[client#GPUI Prompt Bar]].

### Beads card drag tracking

Unit and Docker visual coverage pin the client drag contract at its state-machine and rendered boundaries.

Tests beside this section's code mention cover the strict threshold, source
and target matrices, workspace hover and PTY ownership, guarded queue fences,
generation-tagged overlays, rollback, classifier outcomes, and the five-second
Undo deadline.

Target resolution is pinned twice, because A2's tracks are adaptive. In
[[crates/scribe-client/src/beads_board_a2.rs]] every track's own midpoint must
hit its own queue across the collapsed, both-pinned, and sparse rail states,
an open drawer must claim the pointer over the lanes it covers and give it
back below its own bottom edge, and the gutter, inter-track gaps, right
padding, and everything outside the strip must name no queue at all. Beside
the board state itself, a lifted card is then dragged over a 1200px board
whose track boundaries are written out from the same reservation arithmetic:
each collapsed track takes the drop its own width covers, pinning Blocked
moves the boundary a drop lands on while Done stays a 36px tab at the rail's
right edge, and an open Done drawer takes a drop over In progress. Two of
those drops run all the way through: the collapsed Done tab queues the
guarded `CloseIssue`, moves the card optimistically, and exposes Undo on the
applied result, while the collapsed Blocked tab queues nothing and leaves the
card in its source lane. The ghost is asserted at the mock's 320x36 and at
the scaled size a larger board text gives it. A drag move reported by another
region's board is refused rather than allowed to retarget the gesture against
its own rect, and the release stop the tabs and drawer hold at rest is
asserted absent while a card is in flight, since that release is the drop's.

The Docker visual contract takes its baseline only from the A2/A3 mock
contract.
[beads-board.sh](../tests/e2e/visual/beads-board.sh) mounts the generated
[a2a3-contract.json](../.impeccable/mocks/a2a3-contract.json). The shared
[beads_board_image_oracle.py](../tests/e2e/beads_board_image_oracle.py) reads
its contract environment and running-client RGBA pixels, detects runs, and
scans A2 tracks; [beads-board-oracle.py](../tests/e2e/visual/beads-board-oracle.py)
layers the visual assertions over those measurements. No Flow or rail geometry
is copied into the harness.

Every asserted capture is taken by `await`, which re-captures and re-runs the
capture's own oracle assertion until it passes or 15 seconds elapse, so the assertion is
the wait condition rather than a fixed sleep. Software Vulkan on a hosted
runner presents a frame later than the script's 40 to 600ms pauses allow, and
the script failed whenever it was pinned to four CPUs or fewer. A baseline that
had no assertion of its own waits on the layout assertion describing its state,
and the floor-resize assertion runs straight after the drag, before the floor
is dragged back. Whole-window frame equality cannot serve as the wait: the
terminal cursor and the status graphs below the board never stop repainting.
Two captures stay plain: `a2-drag-base.png`, a hover frame no oracle
describes, and the lanes capture inside `enter_flow`, which follows
`show_board`'s own awaited probe.

The board top every later capture addresses comes from one open-board capture,
not a closed/open diff. The layered chrome paints the board's ground in the
window's base colour, so a diff down the window edge never sees the strip's
own edges, only the pane ring it covers and the shadow it casts past its
floor: it read 202 rows for the 197px strip and aborted the whole suite
(scribe-krzj). `board-top` instead calls the same `find_strip` seam-row search
the functional run's `rail-search` uses, then proves the full `strip_h`
height by finding the header hairline, the 3px floor band, and the centred
grip at their contract offsets from that top.

That first top is the hovered board's, which floats full width. Once the badge
pins it the board becomes its region's top card, inset `PANE_CARD_MARGIN` (6px)
from the region's sides and top, so the suite exports
`BEADS_PINNED_BOARD_INSET` and re-measures `board-top` on the pinned card. From
there the shared `Image` reads x relative to the board's own left edge, the
space the contract is written in, and its two edge columns read the column
beside them, because the 1px accent outline over them is shell chrome rather
than board paint. `tracks` prints window x back for the pointer, `a2-drag`
takes window x, and every contract-relative pointer offset adds the inset. The
pinned grip is the shell's 36px pill centred on the divider band, whose lit
centre row sits 4px below the floor's top, in place of the mock's 34x1 floor
grip a hovered board still paints. That row is also the divider's lighter-toned
rule, so the pill is measured against the rule, and the rule must stand clear of
the floor band.

A2's named captures cover sparse and busy collapsed rails, both hover drawers,
both exclusive pinned lanes, and the native drag state. Extended captures pin
empty copy, overflow without a partial fourth row, 51px hover and focus boxes,
left/center/right metadata columns, the 0.8/1.0/1.6 scale matrix, whole-row
resize remainder, theme movement, a narrow full region, and two independent
split-region boards. Seam runs prove the fixed gutter/right padding, 16px gaps,
36px tabs, equal busy shares, sparse slack transfer, and the generated 0.85
pinned share. The floor oracle measures its 3px band and centered 34x1 grip;
the drag oracle measures the 320x36 ghost, dimmed source, accepted Done wash,
and rejected Blocked edge.

The bd-less visual server answers every board poll with `NotDetected`, which
closes and unpins the board, so the recipe runs the share tap in static-board
mode (`SCRIBE_SHARE_TAP_DROP_BEADS_BOARD=1`): the tap still records the
server's `BeadsBoard` frames but no longer delivers them, and the injected
fixtures are the only board the client sees. Before the pinned board was inset
this went unnoticed, because a board unpinned mid-suite was re-opened hovered
at the same full-width geometry. The keeper re-injects the last fixture so
every capture reads a freshly refreshed snapshot. It is paused for the Blocked/Done hover
regression: each tab must paint its exact generated drawer on the hover's own
next frame, with no injected frame, then remove it after the existing grace.
This is the running-client regression layer for scribe-zwtv.22. The visual
matrix still measures A2 at rest only; the lane scroll axis A2-I7 restored is
proved by
[[test#Test Harness#GPUI Client Headless Suites#Beads lane scroll]] and
[[test#Test Harness#E2E Functional Tests#Real Beads Board Refresh#Lane wheel scrolling and pointer isolation]]
instead of by a substitute visual fixture. The as-built rules live in
[[client#Client#Beads Board CLI Data Source#Board interaction and issue detail]];
real tracker writes remain
[[test#Test Harness#E2E Functional Tests#Real Beads Board Refresh#Card drag writes and pointer isolation]].

### Beads lane scroll

Unit coverage pins A2-I7's two halves where each lives: the offset the board
store owns, and the bounded window the pure presentation model derives from it.

Beside the board state, a wheel resolved through the live rail moves the lane
the pointer is over and no other, clamps at the last row and at the first, and
reports no travel at either end -- which is what leaves a clamped wheel's frame
unpainted while the handler claims the gesture regardless. A lane shorter than
its own body, the control gutter and inter-track gaps, and a workspace with no
board all name nothing to move. An offset is transient view state: the same
rows arriving again leave it alone, a card leaving one queue resets that
queue's offset while its neighbour keeps its own, and `NotDetected` or losing
the region clears every lane's.

In [[crates/scribe-client/src/beads_board_a2.rs]] the window is swept over a
200-row queue at every offset from the top through past the far end: it never
builds more than the body's whole rows plus the two partial ones its clipped
edges expose, and the first row it does build, plus that row's own sub-row
remainder, is exactly the offset -- which is what makes the paint layer's
negative top offset and the model's slice one measurement rather than two.
That bound is the guard on `scribe-jfob`, which filed unvirtualised 200-row
lanes as a perf bug before A2 had a scroll axis to reintroduce them. A lane at
either end, like one at rest, lands its edges on row boundaries and cuts no
row, while a mid-row offset cuts both; the `⌄` cue goes away once the last row
rests on the floor, and an offset out of range for a queue that shrank clamps
rather than painting past its own rows.

The as-built rules live in
[[client#Client#Beads Board CLI Data Source#Board interaction and issue detail]].

#### Whole rows own Tab order and fades

Only window rows wholly inside the lane body take Tab stops, and only an edge that actually cuts a row fades (scribe-y3x1).

At rest a five-row lane builds three whole rows plus two bleed rows below the
body, and only the three take Tab stops; a mid-row offset drops both cut rows
from the Tab order. Accumulated wheel error within a hundredth of a pixel of a
row boundary still paints flush, so it neither fades nor loses a whole row. At
text scale 1.6 a default board's single whole row stays unfaded at rest while
the `⌄` cue still points at the rest. The bug this pins let Shift+Tab from the
Blocked tab focus an invisible bleed row, and dimmed the last whole row of
every overflowing lane at rest; the running-client check is the board visual
suite's row-focus and 1.6-scale hover captures.

### Beads lane head widths

An empty lane is painted and hit at the head width the window's text system measured, not at an estimate.

The test in `crates/scribe-client/src/beads_board.rs` measures through a headless window, whose text system gives every glyph 0.6 em, and drags a card across the edge of an empty Backlog: the last pixel of the measured head is Backlog and the next one is the gap. Later frames keep the stored widths. The pure matrix in `beads_board_a2.rs` takes widths measured on Linux as data. Its starved-pin case also covers half a default window at text scale 1.0, where every head fits but the rows do not: the pin must still fold there, and must not at the 592px floor.

### A dropped board is asked for again

A board the client had to drop is requested again exactly once, and never for a region without a project.

It is dropped when it arrives while a region shows a tab of a project the region is not filed under yet, and when the region loses and regains its project in one frame.

The real board E2E used to miss a Beads button after a split in about one run of six on a busy machine, because nothing asked again.

### Titlebar controls answer Enter once

Pressing and releasing Enter on the magnifier, the equalize button, a tab's Beads button or an empty region's one raises its event exactly once, and the press never reaches the window's root, which would type it into the terminal.

GPUI turns the release into the click, so a control that also acts on the press runs twice.

### Lower region tab bar keyboard access

A lower region's tabs answer the titlebar's keys, on focus handles that outlive a repaint and leave with their tab.

The test in `crates/scribe-client/src/main.rs` paints the real titlebar and lower bar under the view's own root and presses and releases real keys. Left moves along the bar, Ctrl+Shift+Right reorders and keeps the keyboard on the moved tab, and Tab goes on to that tab's magnifier, none of it reaching the PTY. Enter shows the tab and returns the keyboard to the terminal. A letter typed on the focused close button is sent to the terminal, while Enter there closes the tab and moves to the one beside it. Once the server ends both tabs their handles are gone and the terminal has the keyboard.

### Beads keyboard card move

Unit coverage pins the A2-I6 keyboard equivalent of the drag above at its own
state-machine boundary, beside the pointer tests it mirrors.

Only Backlog, Ready, and In-progress rows arm, through the same source gate a
pointer press uses; Blocked and Done never do. Arming targets the row's own
lane first -- a reject, the same as a pointer drag that has not left its
source row -- and Left/Right steps clamp rather than wrap at Backlog and
Done. Escape cancels with no write, leaves nothing for a second Escape to
find, and a stale take reports none. Taking an armed move for a drop lowers
it to the identical `CardDragState` shape a pointer drop produces -- same
workspace, source, source lane, and target lane -- which is what lets it drop
through the exact same guarded write and optimistic-apply functions rather
than a second path. Arming either gesture, pointer or keyboard, clears
whatever the other one had armed, so the two are never in flight together.
A keyboard move is scoped to its own workspace: stepping, cancelling, or
taking another workspace's move is a no-op, and `NotDetected` on one
workspace clears only that workspace's armed move, leaving a neighbour's own
pointer press untouched. A pure `eligible_row_ids` fixture proves the set is
exactly the union of Backlog, Ready, and In-progress card ids from the raw
snapshot, not the windowed visible slice and not Blocked or Done.

The as-built rules and production links live in
[[client#Client#Beads Board CLI Data Source#Board interaction and issue detail]].

### Beads collapsed-lane hover and pin

Unit coverage pins the A2-I1/A2-I2/A2-L1 state transitions
`specs/028-beads-board-contract.md` requires for the Blocked and Done rail
tabs, ahead of the pixel rendering a later bead adds.

The pure A2 matrix sweeps collapsed-empty, sparse, drawer, pinned-busy, and
drag states across the derived 592px all-state narrow floor and 1200px width,
0.8/1.0/1.6 text scale, and max-scale one-row/minimum plus 600px heights. Every
cell asserts non-negative contained tracks, at least one readable whole row,
and no row slice beyond the shared row budget. The existing panel layout matrix
adds the same 592px region at minimum/maximum board height and 0.8/1.6 scale,
asserting every edge remains inside its owner. Separate tests derive
the narrow floor from fixed gutter/drawer geometry and prove a starved pin
auto-collapses at 1.6 without mutating its preference, then restores at a width
that fits.

Tests beside the code they cover default a fresh workspace's Blocked and Done
to a plain tab, open the same drawer by pointer hover or by keyboard focus,
and carry it through the tab-to-drawer handoff without an early close: leaving
the tab for the drawer it opened must not start the grace period, and only
leaving both does, at the same 150ms the board's own hover grace uses.
Entering a different queue while one is already open replaces it outright —
A2-I1 opens at most one drawer per workspace — and the abandoned queue's
stale leave is ignored rather than closing the drawer that replaced it.
Pinning one queue unpins whichever was pinned before it, restoring a plain
tab; a pin also drops a stale hover bit so an unpin cannot resurrect a drawer
the pointer left long ago, and hover expiry can never clear a pin in the other
direction. Escape closes only a transient drawer and never a pinned lane, and
needs no grace to do it. A queue outside Blocked and Done is rejected at every
entry point — pin, hover, unpin, close, and restore — rather than coerced into
one that is allowed, and repeated hover, pin, and unpin events are idempotent.
Separate workspaces pin and hover their own queues independently, and losing a
region or a `NotDetected` reply clears only that workspace's lane pin, height,
and hover state, leaving a neighbour untouched. The lane pin, board pin,
non-default height, and text scale survive a Flow round trip. A cold-restart
fixture restores all four together from the window record, with heights waiting
for their named region like pins do and invalid persisted queues still rejected.
The max-scale resize floor keeps one whole row at every supported scale, while a
ceiling below that floor gives terminal reservation priority. The as-built rules and production links live in
[[client#Client#Beads Board CLI Data Source#Board interaction and issue detail]].

### Flow layout and paint-path guard

The Flow layout engine is pure, so its geometry, ordering and wire routing are
provable without a display server — and one lock invariant is provable there too.

Ranking, ordering and routing are each pinned against a property rather than a
recorded output. Convergence takes the deepest parent, so a node behind two
chains ranks below the longer one. The barycenter pass must reproduce an
inverted rank from its predecessors, which a stable sort alone cannot do. A skip
edge inserts exactly one dummy per intermediate rank. A shared gutter must split
into independently lightable intervals — the property a router emitting whole
edges cannot satisfy, and the reason
[[crates/scribe-client/src/beads_flow.rs#union_wire_runs]] exists at all.

The row budget is asserted at both scale extremes against the normative mock's
214×24 node, and a rank too wide fails layout rather than growing an axis the
strip does not have. An in-memory cycle is rejected instead of looping; `bd`
cannot store one, so this is the only place cycle admission is reachable at all.
[[test#Test Harness#E2E Functional Tests#Real Beads Board Refresh#Flow epic fixture]] records why the
E2E fixture carries disconnected and external-blocker shapes instead.

A benchmark holds ranking plus layout under two milliseconds for a 200-node
epic, which is the admission bound, so the worst graph the server will serve
stays inside the frame budget.

One test opens a real headless GPUI window instead of asserting pure
geometry, because a track_focus/on_click claim is not evidence that the
control actually keeps focus after a draw or that Enter/Space actually
reaches its callback -- [focus-allowlist-revokes-new-overlay-controls](../docs/solutions/conventions/focus-allowlist-revokes-new-overlay-controls.md)
records two prior controls that compiled, passed every pointer-only oracle,
and still could not be focused or did not survive a repaint. It renders one
real FlowRender (a one-node graph, a real FlowBandControl) inside a probe
entity, focuses the band's back-control handle, forces a draw, and asserts
the handle is still focused afterward; then it dispatches a real Space
key-down and key-up and asserts the exit callback fired exactly once. That
exact-once count is also a regression guard on its own: GPUI turns a
focused element's Enter/Space key-up into a synthesized click by itself
(div.rs's own note that pressing enter or space triggers a click when the
element is focused), so a control whose own on_key_down also calls the
action directly fires it twice per activation -- caught here specifically
because [[crates/scribe-client/src/beads_board.rs#BeadsBoards#exit_flow]]
happens to be idempotent enough not to show up any other way.

A second real-window test paints two boards side by side, each in Flow, at the
rects two regions would give them, and clicks each band's `← LANES` at that
region's own coordinates. It exists because the strip once re-applied its
board's absolute offset: an origin-region probe cannot see that at all, since
both offsets are zero there, and the second region's whole strip landed outside
the board's clip -- built, and unreachable. Each click must exit only its own
region's Flow, which pins the geometry and A3-R1's per-region mode in the same
gesture. The two-region siting is the rule
[viewport-edge-fixtures-hide-anchor-bugs](../docs/solutions/conventions/viewport-edge-fixtures-hide-anchor-bugs.md)
states: a fixture with one region cannot tell "anchored to its region" from
"anchored to the window".

Two tests guard the paint path instead of the geometry, and they exist because
the Flow strip once deadlocked every board render. They take the board guard the
way the render pass does, assert a second lock would fail, and then require the
snapshot to be readable through that held guard — in Flow and in lanes alike.
The lanes case is the one that matters most: the original defect looked itself
up *before* testing whether the workspace was in Flow, so it blanked ordinary
boards too. The invariant they encode is
[[client#Client#Beads Flow Layout Engine#Flow mode entry, exit, and scrolling]]'s:
nothing reachable from the paint path may lock the board store. Since the
strip became a cached view the root releases the guard before the strip
renders, so a paint-time lock would no longer hang; it would read past the
cache diff instead, and the same rule forbids it.

### Cached view placement

Two real-window probes measure where a `Entity::cached` board strip and issue
overlay actually land once each region owns one, because caching moved both
subtrees onto a layout root and a layout root loses its own `absolute()`
origin without a word.

The strip probe builds one
[[crates/scribe-client/src/beads_board.rs#BoardStrip]] per region at the rects
two regions would give them, embeds each through the same full-band cached
style the root uses, and moves a real pointer into each region in turn. The
board root's own hover hitbox
([[crates/scribe-client/src/beads_board.rs#BeadsBoards#hover]],
`HoverSource::Board`) is the readback, and probing both regions is what makes
it evidence rather than a smoke test: a strip that was never built reports no
hover anywhere, while a strip built over the wrong region reports its hover at
the *other* region's coordinates. That second reading is the one this suite was
written for — both strips answered at x=10 and neither at x=514, which is a
second region's board painted on top of the first. The overlay probe is its
twin over [[crates/scribe-client/src/beads_panel.rs#PanelLayer]], clicking one
region's dismiss backdrop and requiring the other region's panel to survive.
It applies the same reduce-motion policy as the runtime before drawing the
zero-duration panel transition, so the measurement does not depend on the host
clock advancing between GPUI animation timestamps. The surviving panel proves
the arrangement is sound rather than merely untested.

Both are sited on two regions for the reason
[viewport-edge-fixtures-hide-anchor-bugs](../docs/solutions/conventions/viewport-edge-fixtures-hide-anchor-bugs.md)
states, and both measure instead of asserting existence for the reason
[gpui-layout-chains-fail-silently-and-only-measurement-catches-them](../docs/solutions/conventions/gpui-layout-chains-fail-silently-and-only-measurement-catches-them.md)
states. The design they pin is
[[client#Client#Beads Board CLI Data Source#Cached strip painting]].

### Beads notice toast placement

A real-window probe measures an applied close's toast in its section's top-right corner and clicks both controls it paints there.

The probe sites the toast on the second of two regions, for the reason
[viewport-edge-fixtures-hide-anchor-bugs](../docs/solutions/conventions/viewport-edge-fixtures-hide-anchor-bugs.md)
states: its right edge must sit 12px inside that region's right edge, its top
8px under the board, and its width exactly the fixed 340px. The Undo button
must end one border, the right padding, the close mark, and one gap inside
the toast, and the close mark must centre one border and the right padding
inside it, both on the headline's line box: those are the offsets the
functional E2E clicks from, so the probe is what keeps those coordinates
honest. Clicking Undo must queue guarded `UndoClose` carrying the issue's
title, and clicking the close mark must take a live toast down. A third probe
opens a panel under the toast in the same 504px section, where both sit 12px
inside its right edge and the toast's close mark lands on the panel's. One
press there must take the toast down and leave the panel open: the toast
stacks above the panel, so dismissing a notice never closes the issue under
it. A plain unit
test beside it pins
[[crates/scribe-client/src/beads_panel.rs#notice_slot]]'s text-scale growth,
region clamp, and the no-room cases. The design is
[[client#Client#Beads Board CLI Data Source#Guarded issue writes#Notice toasts]].

### Root-synced child invalidation

One probe pair holds the rule that placement cannot: a child view the root
syncs during its own render has to repaint in *that* frame, because on the
path this was found on no second frame is coming.

The same mount rule now serves persistent terminal bases. The existing probe also verifies `RedrawSignal` ignores hidden-grid changes, wakes for visible/chrome changes, and coalesces multiple changes into one pending wake. The terminal-element check keeps cursor, selection and hover out of the base key while font changes invalidate preparation. Its headless GPUI window also edits one row, verifies the changed shaped text, and checks that the sibling row retains its prepared identity.

The visibility-regain regression pauses root assembly after frame capture but before surface preparation, then publishes final bytes from a producer thread. With cursor and chrome deadlines absent, it asserts a generation change and coalesced wake, stable old paint inputs for that frame, and the latest text on the next capture.

A two-entity probe embeds a child view exactly as
[[crates/scribe-client/src/main.rs#TerminalView#render_beads_boards]] and
[[crates/scribe-client/src/main.rs#TerminalView#render_beads_panels]] embed
theirs -- diff during the root's render, push the changed inputs into the
child, mount through
[[crates/scribe-client/src/main.rs#mount_synced_view]] -- and the child
records the input it last actually painted, which is the only way to tell a
rebuilt subtree from a replayed one. The test then reproduces the single
shape hover-grace expiry has: state changes outside any draw, the root is
notified once, and the one frame that notify earns is the only frame there
will ever be.

The frame count is asserted alongside the paint, and that assertion is the
point. GPUI files a `cx.notify` raised during a draw against the *next*
draw's `dirty_views` and requests no frame to carry it, so any second draw
from any source repaints the child and makes a still-broken mount look
fixed. A probe that lets one in proves nothing. The design it pins is
[[client#Client#Beads Board CLI Data Source#Cached strip painting]].

### Beads board A2/A3 machine contract

`gen-contract.py` reads the approved Beads board mock's normative A2/A3 CSS
and markup into a committed JSON manifest of geometry, typography, color
roles, named states, and interactions, so nothing re-transcribes mock numbers
by hand.

[specs/028-beads-board-contract.md](../specs/028-beads-board-contract.md) is
the canonical prose contract; only its A2 (Ledger + rail) and A3 (Flow)
sections of the mock are normative; the page scaffolding, CURRENT, and
standalone A are reference-only.
[gen-contract.py](../.impeccable/mocks/gen-contract.py) is the machine oracle
that keeps the two from drifting: it parses the mock's own `<style>` block and
A2/A3 markup -- never a second, hand-copied set of numbers -- into
[a2a3-contract.json](../.impeccable/mocks/a2a3-contract.json), a small
committed manifest covering named states (collapsed/hover/pinned/drag for A2,
opened/traced/deep/scrolled for A3) and named interactions. Visual consumers
also receive the mock-derived 0.85 pinned share, A3 node padding/gap, and trace
chip offsets instead of copying those inline-state values.
`just beads-board-contract-gen` regenerates it.

Section scope is enforced by construction: extraction only ever reads bytes
between the mock's own `A2 LEDGER + RAIL` / `A3 FLOW` comment markers, and
both the marker set and each section's required state slugs are asserted
against a hardcoded allowlist, so a renamed, added, or removed section fails
generation instead of silently mis-scoping. A `font` shorthand is expanded to
longhand `font-size`/`line-height`/`font-weight` at parse time so a later rule
overriding only one longhand (`.dr .pri`'s `line-height` over `.d1 .pri`'s
shorthand) merges correctly instead of losing to the shorthand it partially
overrides. Rank/row pitch and the 197px strip budget are cross-checked against
the mock's own `<p class="formula">` prose, the same proof
[check-flow.py](../.impeccable/mocks/check-flow.py) already made for A3 alone.

[check-contract.py](../.impeccable/mocks/check-contract.py)
(`just beads-board-contract`) re-runs the generator fresh and fails on any of:
the committed manifest no longer matching byte-for-byte (stale evidence,
which also catches any changed normative geometry); a missing required named
state or interaction; a reference-only section leaking into the normative
set; a broken rank/row-pitch or strip-budget formula; or a regression in
`check-flow.py`'s own suite, which it shells out to and requires green so
that contract's existing guarantees stay represented rather than replaced.
Rust unit tests and the E2E shell/Python suites below are the intended
consumers: they read named geometry/typography/color fields out of the
committed JSON instead of re-transcribing mock numbers.
[[client#Client#Beads Board CLI Data Source#Board interaction and issue detail|beads_board_a2's `tests::manifest`]]
is the consumer seam: it `include_str!`s the committed JSON and asserts every
exported A2 layout/paint and A3 paint geometry constant matches it.
`beads_board.rs` and `beads_flow.rs` consume those exports, so a regenerated
mock mismatch fails loudly instead of drifting.

The seam is complete in both directions. Each geometry block is read as an
open map, and the test fails unless its keys are exactly the ones checked
against a constant plus the ones listed with a reason for having none
(derived sums, CSS keywords, the mock's canvas width). Each typography role's
font size is checked the same way against the per-role size constant paint
uses. Weights, line heights and letter spacing in the typography block are
not mirrored. One listed exception is a real mismatch rather than a
non-number: A3 `band_pad_right` is 10 in the mock, and the band pads both
sides with `band_pad_left`.

The same checker parses the coverage table in
[specs/028-beads-board-contract.md](../specs/028-beads-board-contract.md),
the only ownership inventory: every normative row needs one owner bead and
one oracle; the manifest's named states must retain visual coverage and its
interactions must retain interaction coverage. This is SCOPE-3's
Speckit-facing materialization gate: there is no second coverage manifest to
update or omit. `just ready`, the matching pre-commit hook, and Quality run
this Docker-free check. It also rejects raw A2/A3 shell assignments and
Flow/board geometry restatements outside the manifest-backed Rust bridge. Its
legacy scan is deliberately visual: it rejects a board-width `/ 5` allocation
or a retired ledger paint marker, not the legitimate five named server queues
and their status handling.

The required PR E2E job runs `just e2e-func-beads-board` and
`just e2e-visual-beads-board`; those Docker runs respectively retain the
interaction matrix and validate the running-client visual capture inventory.

### Beads Flow visual contract

The generated-contract visual run opens a real epic-backed row and captures
all named A3 states: opened, traced, deep, and scrolled.

A standard five-rank graph keeps opened geometry un-clipped at the mock width
and carries one sibling for every queue treatment. The oracle reads node
size/padding/gap, dot size, rank and row pitch, graph/band/ruler/floor bounds,
progress width, and trace-chip anchor from the manifest. Filled and hollow
state dots are sampled at center and rim; cursor fill/keyline, wire endpoints,
on-path brightening, off-path 0.24 dimming, and the generated 14px/6px chip
anchor are separate failures. `IssueFocused` then proves the ready ring becomes
a filled progress dot with a halo while its idle twin remains hollow.

Pointer trace and retained node focus are captured independently. The band's
`← LANES` and mode-pair `LANES` controls are focused through the real GPUI Tab
order, measured as visible band changes, then activated through pointer and
Enter respectively. Returning captures A2 again instead of accepting a closed
or unchanged strip. A far-node Tab walk proves focus auto-scroll reaches the
far clamp.

A second eight-rank graph puts four nodes in rank zero and exceeds the 1552px
strip. Origin, middle, and far captures assert the four-row frontier, 2px
position thumb, no vertical bar, and exact fade predicates: right only, both,
then left only. The fixture deliberately places cursor fills under the sampled
fade edges so the screenshot can distinguish a gradient from empty ground.
The ruler and canvas move under the same scroll offset; the hbar thumb advances
from zero through an interior position to the far edge.

Theme coverage repeats both A2 and A3 under Dracula and requires every sampled
semantic region to move without moving geometry. Queue and priority samples
are compared to the approved mock role vectors relative to live ground rather
than literal theme hex values. The container's forced
`SCRIBE_DISABLE_ANIMATIONS=1` plus `animations = false` makes the complete run
the reduced-motion oracle; trace, focus, scroll, and return semantics must land
on the same final frames. `/output/beads-a2a3-contract-evidence.json` records
the manifest digest and every named/extended capture, and inventory validation
fails if a generated state slug lacks a running-client image.

### Region reports every tab and which is active

Verifies one region's wire payload names every tab of that region, in strip order, with each tab's own split at that tab's index — the report the server persists as the window's layout.

Reporting only the visible pane is what lost tab order and the active tab across a restart, so the assertions are about what is *left out*: another region's tabs are excluded, a lone pane carries no pane tree of its own (the reader rebuilds it from the tab's session id), a split round-trips back through `WireTab::display_tree` to the same shape, and a split's extra pane session stays inside `pane_trees` — `wire_tree_pane_sessions` finds it there, so a reconnect re-files it as a pane instead of promoting it into the strip.

### A pane split never adds a strip tab

The regression oracle for the model this shell shape exists to restore: splitting a one-tab region must not move that region's tab count.

The split runs the way the running client runs it — `split_focused_pane` queues a pane, the reader files the answering session with `TabSessions::insert_pane`, and the pending pane claims it. The assertion is made on the wire payload, not on pixels: the reported leaf keeps its single `session_ids` entry with `active_tab_index` still 0, while `pane_trees[0]` becomes a `Split`. Both panes render, and `close_tab_sessions` returns both sessions, so closing that one tab closes everything the split created.

### Tab switch swaps the whole per-tab tree

Selecting a tab must swap the region's entire layout rather than adopt the incoming session into the outgoing tab's focused pane.

A split tab and a plain tab share one region. `TabSessions::select` at the split pane's would-be position answers `None` — three sessions are live but only two are tab positions, which is the digit/next/prev half of the invariant — and selecting the split tab brings back *both* of its panes at once, while selecting the plain tab leaves exactly one rendered and the split's panes dormant.

### A tab re-anchors onto its surviving split

A tab is keyed by the session it was opened with, so that session exiting must not strand the splits it made.

After a split, only the split's session stays live. `retain_sessions` closes the dead pane, re-keys the tab onto the survivor, and reports it in `promoted_tabs`; `TabSessions::promote_pane` then gives it the strip entry. The region still shows exactly one tab, one pane, and reports that survivor as the tab the server persists — the same collapse rule `prune_workspace_node` applies to a stored tree.

### Tab order spans every region of the tree

Checks that flattening a reported tree yields every region's tabs left to right, including off-screen ones, and that `wire_tree_pane_sessions` finds every region's split panes under the workspace that owns them.

This is the order a reconnect restores the strip to. Collecting only the sessions currently in panes — which the adoption used to do — left every background tab wherever the server's `SessionList` happened to put it. The pane assertion covers the multi-region walk: `wire_tree_pane_sessions` reads the lowered leaves `wire_leaf_display_tabs` produces rather than recursing itself, so tabs and panes can never disagree about which sessions a region's tab already owns.

The [[client#Client#GPUI Client Spike#Project groups in one region|grouping regression]] starts with interleaved tabs under `/work/api` and `/fork/api`. The labels must distinguish the two paths. Moving the selected tab into the other project and then outside both roots must update strip order and the AI launch directory while preserving the selected session, one physical region and the original launch order. A stale replay acknowledgement must not change which pane supplies the launch directory. The final tab leaving a named project appends after existing ungrouped tabs.

### Pane split-tree logic

The pure  split-tree drives the "Pane layout" keybinding actions (`close_pane`, `cycle_pane`, `focus_left`/`right`/`up`/`down`) beneath the  entity wrapper, so its navigation and mutation logic is asserted directly without a GPUI context.

Over a 2x2 pane grid the suite exercises the surface the entity tests do not reach directly:  resolves a direct neighbor on all four axes and wraps to the opposite edge along the same column when none exists;  cycles panes in depth-first order and wraps past the last leaf;  exchanges two leaf positions; and  promotes a closed pane's sibling while refusing to remove the sole remaining leaf.

### GPUI Negotiated Keyboard Routing

Production-seam and live-terminal tests close the gap between the golden byte encoder and the focused pane that supplies its mode. They exercise [[crates/scribe-client/src/main.rs#encode_key_down]], [[crates/scribe-client/src/main.rs#encode_key_up]], [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#keyboard_mode]], and [[crates/scribe-client/src/input.rs#encode]] without replacing the encoder.

#### Production Shift Enter uses the live mode

A GPUI Shift+Enter event encoded with focused Kitty disambiguation must produce exact `ESC [ 13 ; 2 u`, the production regression for Pi prompt newline insertion.

#### Kitty Enter ends split scroll

Plain Kitty Enter ends a split-scroll view like legacy CR, while Shift+Enter keeps it open to extend a Pi prompt.

#### Kitty set reset push and pop stay live

A live `DisplayOnlyTerminal` parses Kitty replace/difference/push/pop sequences. All five bits map independently; reset removes only its bit, push replaces the active view, and pop restores the prior entry.

#### Keyboard modes stay screen and pane local

Two terminal instances prove negotiation never crosses panes. One terminal then carries distinct main- and alternate-screen stacks across repeated DEC 1049 switches, proving the mode read follows the active screen instead of a window-global cache.

#### DEC modes survive the Kitty opt out

Live DECCKM and DECPAM sequences set `app_cursor` and `app_keypad`; disabling `keyboard_protocol_enhanced` clears all Kitty flags while preserving both DEC modes, and their reset sequences clear them normally.

#### Key releases bypass the press router

A GPUI key-up emits the Kitty event-type release through the generic encoder and emits nothing in legacy mode. Root key-up wiring calls this seam directly rather than entering overlays, bindings, share routing, or Codex compatibility.

#### Composed text follows the keyboard owner

One session is driven through each keyboard owner with an IME commit.

The terminal receives the text. Vi mode, a modal dialog and a pending share prompt send nothing to the PTY. The find field sends nothing to the PTY and takes the composed text as its query.

#### A release follows its press

A key release reaches the PTY only when the press of the same key did, whoever owns the keyboard when it comes up.

##### A release with no forwarded press is dropped

A release whose press never reached the encoder sends nothing: the case of a key typed into the Beads editor, of the Escape that closed the find field, and of a key held while the window lost the keyboard.

##### A forwarded press gets its release whoever owns the keyboard

Up is pressed in the terminal and a dialog opens before it comes up. The application still receives the release, exactly once.

##### A release is owed to no other session

A key goes down in one pane and the focus moves to another before it comes up. Neither pane receives the release.

##### A shifted symbol released after Shift still pairs

Shift+1 goes down named `!` and comes up named `1`. The release is sent, named as the key that went down. With a second key held as well, nothing is paired.

##### A mirror pairs releases the same way

Through the mirror's key path, a key the session saw go down gets one release, and neither a bound chord the mirror drops nor the guarded Ctrl+Z sends one.

##### Vi mode pairs a release with its press, not with the modifiers at release

Ctrl+C reaches the application in vi mode, and its release still does after Ctrl is let go first. A swallowed bare key sends no release even with Ctrl held at release, and neither does a bound chord.

##### The owed set is bounded and per session

[[crates/scribe-client/src/key_router.rs#ForwardedPresses]] is checked on its own, without a window.

It pairs a renamed shifted symbol only when it is the one key owed and never across another layout's glyphs. It pairs by key name whatever its case, owes nothing in a mode that reports no releases, voids an earlier press when the key goes down again, owes one session nothing for another's presses, and drops the oldest key past its bound.

#### A composition ends with the owner it started under

A dead-key mark is cleared when the find field consumes the composed character's press, and a composition is retired by the first paint after a dialog takes the keyboard. The same owner keeps its composition across paints.

#### Escape answers a modal before a Beads surface

With a modal dialog up and a transient lane drawer open, Escape dismisses the dialog and leaves the drawer open.

#### Codex Alt Enter fires once on press

The compatibility mapping accepts only an initial Alt+Enter press in a Codex pane: legacy mode emits LF, negotiated Kitty mode emits Shift+Enter CSI-u, and repeat, release, non-Codex, Shift, or Control inputs are declined.

#### Report all keys covers text specials

Enter, Tab, and Backspace each emit their Kitty CSI-u codepoint under report-all-keys instead of falling back to CR, HT, or DEL.

#### Associated text excludes C0 and C1

An associated-text payload containing printable Unicode plus C0/C1 controls retains only printable scalar values in the CSI-u text field.

### Grid pointer gestures

Headless regressions for [[crates/scribe-client/src/main.rs#TerminalView#end_grid_gesture]], driven through the grid's own press, move and release handlers.

#### A selection released off the grid stops following the pointer

A selection is dragged, the button comes up below the grid band, and the pointer moves on with no button held. The selection keeps the span it had at the release, and the next output drops it because the drag guard was cleared.

#### A selection stays with the pane it started in

A selection is started in one pane and a shortcut moves the focus to another, whose application tracks every motion. The drag still extends the first selection and sends the other application nothing.

Whether the button is then released or its release is lost, the first pane's drag guard is cleared, so its next output drops the selection.

#### A forwarded press released off the grid is paired

With button-event tracking on, a press is forwarded and the button comes up off the grid. The application receives exactly the press and its release at the same cell, and no drag report for the bare move that follows.

#### A release off the grid ends every chrome gesture

A pane-divider, workspace-divider, scrollbar-thumb, jump-control and link gesture each end on a release off the grid, and none sends anything to the PTY.

#### A release a child swallows still ends the gesture

A real mouse-up is dispatched over a child that stops the left press and release, as the find box does. The selection drag ends and the application gets exactly the release of its forwarded press.

This is the only test here that goes through GPUI's dispatch; with the listener in the bubble phase it fails with the drag still armed.

#### Each forwarded button gets its own release

A forwarded right press comes up off the grid and is released; a left release in between is not reported. A middle click during a left hold leaves the left button held, so the drag that follows is a left drag and ends with a left release.

#### A forwarded release goes to the pane that got the press

A press is forwarded in one pane, the focus moves to another, and the button comes up there. The first pane gets its release at the last cell it heard of; the other sees neither a drag nor a release.

When the other pane reports every motion, its own motion report does not move that cell: the release still names a cell of the first pane's grid.

#### A lost release ends the gesture on the next bare move

A forwarded press whose button-up never arrives is released by the next motion with no button down, and by a window deactivation. A selection drag in the same situation stops following the pointer.

#### A second button clicked during a hold does not end it

Left is forwarded and held, Middle is clicked, and the next motion reports no pressed button, as Wayland does. The drag goes on as a left drag and ends with the real release. A selection drag survives a right click the same way.

#### A release with no forwarded press is not reported

With mouse tracking on, the release of a click that forwarded nothing sends nothing, and neither does the release of a Shift-press selection once Shift is let go.

### GPUI keybindings dispatch

Verifies the ported  parser and  dispatch so no configured shortcut regresses across the GPUI cutover.

Driving each action from its default binding, the suite asserts every one of the 50+  variants resolves to its named value, that command-palette/settings/find produce the right , and that the seven terminal shortcuts emit their fixed escape sequences. It also checks combo parsing (`cmd`/`super` → platform modifier, named keys, rejected garbage), exact-modifier matching that ignores the GPUI function flag and is case-insensitive on the base character, key-down-only gating (press and repeat match, release does not), and that invalid combos are skipped without aborting the parse.

One case guards the `equalize` default in particular, because it is the action the GPUI rebuild shipped without a binding at all: its `ctrl+shift+e` chord must still resolve to `LayoutAction::Equalize` through the full dispatch order, which only holds while no other configured action claims those keys.

Four cases lock , the rule that kept `close_tab` and `new_window` unreachable until it existed. Every entry in  must resolve to its overlay *and* match no default binding, so a future overlay chord cannot quietly land on a user action; the `close_tab` and `new_window` defaults must resolve to their `LayoutAction` and be declined by ; a config that rebinds `close_tab` onto an overlay's own chord must still reach the action; and a key release matches no overlay chord.

#### Dispatch precedence is pinned

Which action fires when a config binds one chord to several is decided by position in the dispatch table, so the whole order is written out in `a_shared_chord_goes_to_the_same_action_it_always_did`.

The test reads the order from the dispatcher: every remaining action is bound to one chord through the config's own key names, the one that fires is recorded and unbound, and so on. Panes come first, then workspaces, then tabs with `new_window` and the AI tabs ahead of `new_tab`, then clipboard, scrollback and zoom, then the palette, settings and find, and last the fixed escape sequences. Because it starts from the keys of `[keybindings]`, it also fails if a key fires nothing or two keys fire the same thing. `the_action_table_is_the_dispatch_order_and_covers_the_config` then requires that observed order to be the action table's own, `Bindings::NAMES` in [[crates/scribe-client/src/keybindings.rs]].

In [[crates/scribe-common/src/config.rs]], `keybindings_keep_their_key_names_and_defaults` pins the other half of the format: the 56 key names in order, and off macOS every default chord.

### GPUI tab session strip

The tab strip must keep each label paired with its session as shortcuts, drags and IPC updates change the order.

Dragging a [[client#Client#GPUI Client Spike#Project groups in one region|project group]] in either direction preserves member order, the selected session and launch order. Dropping in place or acting on a stale strip must leave the order unchanged. Exercise both bars. A 3 px movement on a label or tab must still select it. Scroll to hidden groups during drag and verify that the selected tab remains visible after the move. An isolated client restart must restore the new order without launching new shells. A dormant shell changing directories after restart must be searchable under its new project before selection. When dragging one tab across regions, compare the insertion gap with the final project order. Escape must undo an in-strip swap.

The suite drives the shortcut side —  appends and focuses a new tab, `focus_next`/`focus_prev` wrap in both directions, `select` jumps by index and reports no change for an out-of-range or already-active position — and the server side, where  preserves the focused session across a `SessionList` rebuild (falling back to the first tab when it is gone) and `remove` clamps the cursor as tabs exit. One case guards the attach feedback loop: because the server re-announces `SessionCreated` to acknowledge every `AttachSessions`, `insert_active` must report a known session as "not added" and leave the selection untouched.

#### Selection never leaves its region

Every way a tab can be chosen — a digit, a click resolved to a session, a next/prev walk off the end of a region — moves only its own region's shown tab and leaves every other region's exactly where it was.

This is the regression that motivated the per-region model: with a flat strip and one cursor, any of these could name a tab of another region, and the pane that then adopted it belonged to whichever region held the window's focus. The test drives all three against a two-region strip and asserts the untouched region's shown tab after each, plus that re-showing an already-shown tab reports no change so no redundant attach is issued.

#### Exit refocus stays inside the workspace

Removing the shown tab hands the selection to the nearest surviving tab of the *same* region — successor first, then predecessor — which is now a clamp inside that region's own list rather than a filtered search over the window.

The reconcile pass adopts whatever the refocus selects, so a cross-region choice here is what dragged sessions between regions; a region's tabs being its own removes that path entirely. The test also pins that the neighbouring region's shown tab does not move.

#### Emptying a region drops it

A region whose last tab is removed is dropped and refocuses nothing, rather than handing its selection to the strip-adjacent tab of another region.

The flat strip had to fall back across the strip here, which named a session in a different region and pulled it out of its own region when the reconcile pass adopted the answer. The test removes both tabs of one region and requires the survivor region to keep its own shown tab, the dropped region to answer `None`, and every surviving tab to keep its workspace.

#### Digit select is workspace-scoped

[[crates/scribe-client/src/tab_session.rs#TabSessions#select]] takes the region explicitly and indexes only that region's tabs, so a `select_tab_N` digit lands on that region's Nth tab and cannot reach a window-global strip position.

Aimed at the second region, digit 2 must pick that region's second tab, digit 1 its first, a digit past the region's tab count is ignored, and reselecting the shown tab reports no change. The same digit aimed at the first region picks that region's tab, which is what a window-global index could never do.

#### Reorder and addresses stay region-local

A drag swaps positions inside one region's tab list, and the addresses the bars are clicked through pair one-to-one with the render model so a row position always resolves to the tab that drew there.

Reordering one region must leave the other region's run untouched, the shown tab must travel with its slot rather than with its index, and an out-of-region position is refused rather than clamped into a neighbour. The test also checks that [[crates/scribe-client/src/tab_session.rs#TabSessions#addresses]] and `to_tab_data` agree in length and order, that a strip position carries its region-local index, and that each region underlines its own shown tab — two active tabs in a two-region window, not one for the whole strip.

#### Region runs are structural

Returning to an earlier region and opening a tab there files it in that region's own list, so the strip's region runs are contiguous without a normalizing pass.

A window-global list appended it at the end, producing `left, right, left` — a run the titlebar cannot anchor without overlapping two groups at one region edge — so a regrouping sort had to run before every paint. The test opens a tab in the earlier region and requires the flattened order to be `left, left, right` with the later region's shown tab untouched.

### GPUI tab task labels

Locks source ownership behind , so native application titles outrank AI task-label fallbacks and blank resets reveal the next valid source.

A task label appears while no native title exists and leaves sibling tabs untouched; window title owns AI metadata; icon title owns later window updates until reset; blank native sources reveal the next retained fallback; and identical updates, repeated clears, and unknown sessions report no change.

### GPUI terminal chrome metadata

Locks the per-session merge rules of , the store the IPC reader fills from the terminal-chrome messages and the status bar reads once per frame.

The suite writes a CWD, branch and env status for one session and a CWD for another, then asserts the fields land independently, that a sibling pane's update never leaks across, that `set_git_branch(None)` really clears the segment (the server sends it when the CWD leaves a repository, so treating `None` as a no-op would strand a stale branch), and that  drops only the exited session.

### GPUI terminal chrome labels

Verifies that  and  lower a `SessionContext` onto the status bar the way the legacy client's `frame_status_snapshot` did.

A context with `remote: false` yields no host label — a local pane must keep this machine's own name — while still exposing its tmux session, a remote context yields the host, and a remote context with an empty host falls back to the local label rather than rendering a blank segment.

### GPUI workspace naming and reseed

`SessionList` seeds the strip, including inactive tabs. `Subscribe` replays the current working directory for attached sessions without waiting for the next shell prompt.

Seeding from `SessionList` adopts the listed CWD and context, preserves a live branch omitted from the snapshot, and prunes missing sessions. Workspace names and project roots are replaced together. A blank rename or an unnamed workspace on reconnect clears both, so later write replies cannot match a retired root.

Server tests verify that a launch directory can be corrected by probing the process, a shell report takes precedence, and duplicate IDs in one subscription produce only one reply per session. If the directory changes during a Git lookup, the list must reflect the new CWD and project rather than undoing the live update.

The routing test checks directory and rename frames before and after the owner detaches. An attached viewer gets no duplicate, a dormant viewer in the same window receives both frames, and unrelated or pre-`Welcome` connections receive neither. A trailing marker detects extra frames.

Handoff tests distinguish a reported nested-shell directory from a probeable launch directory. A legacy sender's known path survives. The first matching report after takeover must publish once before repeat suppression resumes.

### Config load with removed keys

Confirms a config carrying every removed appearance key deserializes without error and leaves the GPUI-consumed surface intact, satisfying the parity inventory's "Removed configuration keys" rows.

The test parses the removed-keys TOML into , asserts the live appearance fields (font, font size, theme) parsed correctly, then resolves the full  snapshot and checks the theme, derived chrome colors, and parsed bindings all populate — proving the removed keys are inert and never reach the paint path.

### AI hook setup runs once per installed version

On macOS the client's startup is the only thing that runs the Claude and Codex setup scripts, and it now runs each once for every installed version as well as when the registration has gone missing.

The decision and the stamp that records a successful run are platform-neutral ([[crates/scribe-client/src/hook_setup.rs#setup_is_due]], [[crates/scribe-client/src/hook_setup.rs#repair_if_due]]) so they are tested on every platform. A new version, or the same version from a moved bundle, makes setup due with the registration intact, which is the case the hand-kept check could not see; the same build with its registration intact does not. A run is recorded only when it succeeded, so one version runs once and a failed run is tried again at the next launch; with no state directory to keep a stamp in, only a missing registration runs the setup. A Claude setup or stamp that fails must not stop the Codex setup from running and being recorded.

### A config that cannot be read fails closed

A client given a load error starts on its fail-closed settings, says so once, and returns to the user's settings at the first good load.

Paste confirmation and the clipboard focus gate are on, both clipboard modes deny, every Smart Selection rule is kept with no action, and appearance and keybindings are the defaults. The recorded reason is the error's first line with nothing the file quoted. A missing file is not a failure and keeps the permissive defaults. A further failed reload changes no setting, updates the recorded reason to the current error and is announced; a failed reload of a good config keeps that config, is not a fallback, and is announced each time it happens.

A real directory watcher signals removal. A clock-driven reload keeps paste confirmation enabled through truncation, whitespace, and removal, notifies the server at the first observation, and applies defaults only at the second look. A newer save supersedes the timer. A dangling link at the deadline keeps strict settings; at startup it selects the fallback. A watcher frame received on fallback also keeps the server fail-closed through a truncation followed by invalid TOML. Whitespace alone, including a nonbreaking space, settles to defaults in both processes.

### Config live reload

A scripted reload confirms that edits to theme, font, tab/status geometry, and keybindings reapply live without a restart, backing the `ConfigReloaded` parity row.

Building a  from an initial config and calling  with an edited config, the test asserts the returned  flags the theme and font as changed, the resolved theme/chrome and font metrics actually updated, and the re-parsed  reflect the new combo. Companion cases assert an opacity-only edit is scoped to `opacity_changed`, a `tab_height` / `tab_bar_padding` edit is scoped to `tab_geometry_changed`, a `status_bar_height` edit is scoped to `status_geometry_changed`, and an identical config reports no change.

Those cases prove the plan is computed correctly, but not that a running window ever asks for one. The child cases below cover the runtime path that closes that gap — watcher signal, foreground poll, painted font, and the outbound `ConfigReloaded` — and  drives the whole chain against a real window.

#### Watcher signal collapses a burst

Confirms  turns the several `notify` events one editor save emits into exactly one reload, and reports nothing when the file is untouched.

The test polls a fresh signal (no reload due), fires three `signal()` calls to stand in for the delete/create/modify sequence a save-by-rename produces, and asserts a single  consumes all three and the next poll is clean. This is the property that lets the foreground poll on a timer instead of waking per filesystem event without either missing a save or reloading three times per save.

#### Runtime applies a watcher-signalled edit

Drives the full foreground path — signal, poll, reload, read back — over , proving a window only reloads when the watcher fires and that every live surface swaps in one step.

Using  so no real config directory is touched, the test asserts an unsignalled poll does not reload, then signals and applies an edit changing theme, font, opacity, and the command-palette combo at once. It checks the plan flags all three surfaces, the resolved theme and font actually updated,  carries the new value to the opacity hook, the re-parsed  expose the new palette key, and the consumed signal leaves no second reload queued.

#### Grid font tracks the live appearance config

Verifies  derives the grid's painted metrics from `[appearance]` so a font edit changes pixels rather than only the stored config.

The test builds metrics from an edited appearance block and asserts the family, size, `line_padding`-inclusive row height, and the cell advance reported to the server all follow the config. A companion assertion drives `font_size = 0` and checks the value is clamped to the floor, so a bad edit degrades to a small grid instead of collapsing the window to nothing.

#### Reload announces ConfigReloaded

Backs the `ConfigReloaded` parity row at the protocol boundary: the reload path must put the message on the wire, ordered ahead of whatever the user types next.

Driving  followed by a `KeyInput` on the same ordered writer channel, the test asserts a `ClientMessage::ConfigReloaded` is dequeued first. Ordering is the point: the server must have re-read the config before it interprets the next keystroke, otherwise a policy edit applies a keypress late.

#### A remote window keeps its reload to itself

A local window's reload announces `ConfigReloaded`; the same reload in a remote window puts nothing on the wire.

The file that changed is on the window's own machine, so the frame could only ask the host to re-read its unchanged file, and a host drops it from a peer ([[server#Server#Updater#Updates stay on the owning machine]]). The test calls the one announcing function with and without a remote target and reads the outbound queue.

### Find overlay

Covers the pure halves of : the query/reply state machine, the viewport projection of the server's absolute grid rows, and the recolouring that turns a match into painted cells.

Scribe-1mpq added a fourth pure half: that the row's pointer controls drive the identical state transitions the key table does (see below).

None of these prove the running client finds anything — the round trip they stand in for is a wire property, verified end to end by `tests/e2e/visual/find-overlay.sh` (`just e2e-visual-find`), which asserts `SearchRequest` leaving the real client and `SearchResults` coming back from the real server while screenshotting the overlay and its highlights, its highlighted match moving when the next control is clicked, and every highlight dropping when the close control is clicked. Its scrollback phase writes 64 matching rows, cycles past one viewport of them, requires the shell's `find match scrolled into view` trace to grow twice, and compares the cropped grids, proving an off-viewport current match moves and repaints rather than merely changing hidden overlay state.

The visual fixture disables the terminal cursor with DECTCEM before capturing
its quiet baseline. That removes only cursor blink from the comparison; the
full grid remains cropped and the 40-pixel ceiling still detects stale search
highlights after Escape.

A split-pane phase proves the overlay's mount point rather than just its wire
round trip: the overlay searches only the focused pane
([[crates/scribe-client/src/main.rs#TerminalView#send_search_request]] targets
`shared.focus`), so it must paint inside that pane and nowhere else.
With the pane split and the LEFT pane focused, opening find must add lit
pixels to the LEFT half of the grid and leave the RIGHT half flat within
noise. `half_ink`, ported from `tests/e2e/visual/pane-workspace-layout.sh`,
counts them per half; a box still mounted on the window root instead of
[[crates/scribe-client/src/main.rs#TerminalView#compose_pane_content]]'s
`grid_slot` paints over the RIGHT pane regardless of which one is focused,
failing this phase.

#### Active chrome contrast

Headless coverage pins the typed query to active tab text and the placeholder to muted tab text.

It requires the placeholder alpha to stay lower, the panel alpha to remain at least 98%, and the opaque border to keep the theme accent's RGB channels. The keyboard-owning surface cannot regress to dim chrome or a literal palette.

#### Grapheme-safe editor model

The headless query model proves movement, deletion, replacement, and cut preserve whole graphemes.

A joined emoji family deletes as one unit. Select-all replacement strips a pasted newline into one line, and cut returns the exact selected text while leaving an empty model.

#### Word movement and deletion

The headless word-edit sequence reduces `junk wrong needle` to exact `needle`.

Two word-left moves reach `wrong`; forward word delete removes it, then backward word delete removes `junk`. A second check keeps `one_two, naïve` selection and word deletion exact across underscores, punctuation, and Unicode text. The running X11 test drives the same sequence.

#### GUI edit key table

[[crates/scribe-client/src/search.rs#find_input_action]] is table-tested for the fixed GUI edit operations and configured clipboard bindings.

Coverage includes Ctrl select-all/copy/cut/paste, Ctrl+Shift word selection, Ctrl word deletion, Command line motion/deletion, Option+Shift word selection, Shift+Insert, and a non-default configured paste binding. The explicit binding-match input keeps the table pure.

#### Caret and selection render feedback

[[crates/scribe-client/src/search.rs#find_editor_visual]] switches between a caret and an accent-backed selection highlight.

A headless GPUI window draws the production overlay and asserts the measured caret canvas is mounted for the collapsed state and removed after select-all, while the query input remains mounted.

#### Overlay-owned caret blink

A headless executor observes visible → hidden → visible across two exact [[crates/scribe-client/src/search.rs#CURSOR_BLINK_INTERVAL]] advances.

Disabling `appearance.cursor_blink` through the live reconfigure method cancels that task and leaves the caret visible across two more intervals.

A dialog opened over the find row takes the caret away with the keyboard, and closing it gives both back.

The matching-image X11/wire run adds four user-reachable editor phases before the existing highlight/cycle/close checks: `eedle` + Home + `n` emits exact `needle`; Ctrl+A changes the query crop; the word-edit sequence emits exact `needle`; and a custom configured paste chord consumes a newline-bearing clipboard payload into exact `needle` without any `KeyInput`. It then proves Ctrl+C/Ctrl+X against `xclip`, observes the cut query `eedle` on the wire, and restores `needle` through Shift+Insert. Three query-only crops 350 ms apart span the 530 ms blink interval and require a caret-sized pixel delta.

#### A typed query asks the server once

Every request costs the server a full-scrollback scan, so the overlay debounces edits; this pins that a burst coalesces into one request for the settled text, that every kind of edit still re-asks, and that a no-op edit does not.

Two edits inside one debounce window emit nothing until it elapses and then emit a single `::QueryChanged` carrying the final query. Typing, pasting, Backspace and Delete each re-ask once settled, while popping an already-empty query, clearing an already-empty query, and a control character emit nothing. Dismissing retires a scheduled request, so a closed overlay never searches on.

#### A stale reply never replaces live matches

A pause mid-word settles the query and sends it, so several replies can be in flight at once and the answer to an abandoned prefix must never be shown.

 ignores a  answering an earlier query, adopts the one answering the typed query, and adopts any given reply exactly once — so a redraw cannot reset the match the user has cycled to.

#### Cycling wraps and drives the counter

The inline `n/m` counter is the only feedback the overlay gives about where in the match list the user is, so the cycling and the counter have to stay in step.

`next_match` and `prev_match` wrap in both directions, the counter reads `1/3` at the top of a three-match list, a query with no matches reads the compact `0/0` instead of prose (scribe-1mpq folded the old `Find  no matches` header into the counter's fixed-width slot, which never has to reflow the controls beside it), and cycling an empty match set is a no-op.

#### Pointer controls drive the same transitions as the key table

The find row's previous/next/close controls exist so a pointer-only user reaches the same transitions the key table already drives; the regression is a click landing on the box instead of an actual `on_click` handler.

The test opens a real headless GPUI window ( inside a fixed-size `.relative()` mount standing in for the pane's `grid_slot`), seeds a two-match query, and draws the window so the control row is actually laid out and hit-testable. It then computes each control's on-screen center from the same named layout constants  uses — border width, row padding, control size, and the gap between controls — so the click coordinates cannot drift from the production geometry, and asserts `simulate_click` at the next/previous/close centers drives `current_index()` and `match_count()` through the identical transitions `next_match`/`prev_match`/`dismiss` produce, plus the same `Dismissed` event Escape emits. Run against the old two-row, keyboard-only box the click on the next control's computed position lands on the header row's own click-swallowing handler instead of any button, so `current_index()` never leaves `0` and the assertion fails cleanly.

#### Clicking a control parks focus in the query field

The row's three controls dropped `track_focus` (scribe-2yw1); a click still has to leave the keyboard somewhere reachable, or the fix trades one dead affordance for another.

Reusing the [[test#GPUI Client Headless Suites#Find overlay#Pointer controls drive the same transitions as the key table]] probe, the test drives `simulate_click` at the next control's centre and asserts the overlay's own `focus_handle` — not a per-control handle, which no longer exists — is focused, then that a further typed character still extends the query. The first assertion is the regression: before the fix, `find_control`'s `on_click` never called `window.focus`, so a click focused nothing at all. The second guards against a fix that parks focus somewhere the overlay can no longer take input from.

#### A click on the overlay swallows the paired release

The overlay's mouse-down stop kept a click from reaching the grid's press handler; nothing kept the matching mouse-up from bubbling there instead (scribe-uu2y), leaking a release to a mouse-tracking application that never saw the press.

The overlay paints inside the pane's own `grid_slot`, so the leaked release still resolves to a real cell and reached [[crates/scribe-client/src/main.rs#TerminalView#forward_mouse_release]], which at the time could not tell a leaked release from one whose press it actually forwarded — a mouse-tracking application (vim, htop, tmux) would see a button go up it was never told went down. The reporter now sends a release only for a press it forwarded, so the overlay's stop is a second guard rather than the only one.

The test wraps the same `grid_slot`-shaped probe [[test#GPUI Client Headless Suites#Find overlay#Pointer controls drive the same transitions as the key table]] uses in an outer container standing in for the workspace's own press/release gate, recording every press and release that reaches it. A click on the box's plain chrome and on each of the three controls reaches neither handler, while a press-move-release gesture that starts and ends clear of the overlay still records both — proving the fix does not swallow a real in-grid drag. The box's own stop covers the whole row, so it alone is enough to pass this assertion; the control-level stop added alongside it (search.rs's `find_control`) only becomes load-bearing if the box's is ever scoped down, which is why the fix keeps both rather than relying on either alone.

#### Cycling scrollback matches into view

The pure `scroll_delta_to_current_match` helper centres an off-viewport match in the server's negative-scrollback coordinate space.

The headless regression cycles a negative row, asserts its `Scroll::Delta(5)`, then rebases its viewport by five rows and finds exactly one current span at row one; the row is therefore both brought on screen and highlighted.

#### Only on-screen matches are highlighted

The server reports absolute grid rows including negative scrollback rows, while this client paints the active viewport only; clamping an off-screen match onto a visible row would highlight text that does not match.

 drops matches above and below the viewport, clamps a span to the last painted column, marks exactly the current index, and yields nothing for a degenerate grid.

#### Matches inside the split-scroll pin are painted on their own rows

Three matches are projected through a pinned viewport: one on a scrolled row, one behind the pin, one on a pinned row. Only the two on screen are painted, each on the row that shows its line.

#### A match behind the split-scroll pin is scrolled into view

With the pin up, a current match on a line behind the pinned rows is not on screen although the plain offset range covers it. Cycling to it scrolls it onto the middle scrolled row; matches on a scrolled or pinned row scroll nothing.

#### Matches recolour the cells they cover

Highlighting has to go through the per-cell resolve step rather than being drawn over the finished grid, because the current match inverts its foreground for contrast.

Applying spans to one resolved row leaves every cell outside them untouched, gives the current match the opaque accent plus its contrast foreground, and gives a passive match its own background blended towards the accent with its text colour preserved.

#### The overlay's query reaches the wire

The overlay can only ask; the sink is what turns the ask into a frame, so the lowering is asserted on the outbound channel.

 enqueues a `ClientMessage::SearchRequest` naming the session, the query verbatim, and the 256-match limit.

### Tab mirror re-wrap

Pins [[crates/scribe-client/src/mirror_window.rs#rewrap]], the pure step that lets a mirror show a tab's screen at its own size while the PTY keeps the tab's, and the mirror's own walk back through the pane's whole buffer.

See [[client#Client#GPUI Titlebar#Tab mirrors]] for the surface these feed.

#### Narrowing re-wraps a line and follows the cursor

A line wider than the mirror is re-chunked onto more rows, each padded to the mirror's width, and the shell cursor lands on the cell it marked in the tab.

#### Widening joins soft-wrapped rows

Rows the terminal soft-wrapped (`WRAPLINE` on their last cell) are joined back into one logical line when the mirror is wider, while hard line breaks stay breaks.

#### A short mirror keeps the live bottom

Blank rows below the cursor are dropped and the bottom of the re-wrapped screen is kept, so the live prompt stays in view in a mirror shorter than the tab.

#### A wide character never splits

A double-width character that would straddle the mirror's right edge moves whole to the next row together with its spacer cell.

#### Scrollback fills a mirror taller than the tab

Scrollback rows above the tab's screen fill a mirror with more rows than the tab, soft wraps join across that seam, and the cursor stays on the live line.

A wider mirror asks for proportionally more history, because joined rows shrink.

#### Scrolling back walks the whole buffer

A pane scrolled to its oldest line still hands the mirror every line of its buffer. The mirror's wheel walks that buffer back from the bottom, holds at the oldest line, and reports when it is back at the bottom so the live view resumes.

#### An alternate-screen wheel reports a tab cell

A wheel over an alternate-screen mirror is reported at the tab cell under the pointer, measured on the font-scaled grid. Spare room past the fitted grid clamps onto the tab's last row or column, and a pointer off the grid reports nothing.

#### A streamed frame paints at its own size

A program-rendered frame ([[server#Tab Mirror Streams]]) parsed through [[crates/scribe-client/src/mirror_window.rs#feed_mirror_frame]] yields a grid of the size the frame names, with the text and cursor the ANSI placed.

The grid is only live for that size, so a frame from before a resize paints nothing; a frame naming a new size regrows the grid before it is drawn; and dropping the feed leaves nothing to paint.

### Tab mirror size

Pins how a tab mirror's opening size follows the last user resize, kept by [[crates/scribe-client/src/mirror_size.rs]] while the position is never remembered.

#### A remembered size opens on the display

With no resize yet a mirror opens at its share of the source window; once one exists, a remembered size wins.

A size saved on a larger display is capped to the current display, the minimum floor still applies, and an overhanging mirror is shifted back on screen without being resized.

#### A saved size is validated

A written size reads back unchanged, while a side outside 100 to 16384 logical pixels or an unparseable file is ignored rather than opened, and fractional pixels round to whole ones.

### Cell-accurate paint path

Locks the pieces of  that can be asserted without a display server: the snapshot's per-cell state, the box-drawing quad reduction, and the font configuration each shaped run carries.

None of these prove the running client paints anything — a headless case passes identically whether or not the app constructs `TerminalElement`. They exist to pin the pure inputs the paint call consumes, so a regression shows up as a failing assertion rather than as a wrong screenshot. The painted result is a visual-E2E property: bead `scribe-38e.63` confirmed per-cell SGR colours, seamless box joins, a live `appearance.ligatures` flip, and `U+F09B`/`U+F121` resolving through the embedded fallback face against a real X11 window, per .

#### Combined color flags preserve order and alpha

The native sRGB resolver preserves BOLD promotion before INVERSE, HIDDEN and DIM, including combinations where DIM affects a swapped or hidden foreground. Theme alpha remains unchanged.

The existing palette tests also cover every truecolor byte, ANSI overrides, cube/greyscale entries and named dim aliases. Theme tests check a second reload updates semantic colors and ANSI alpha without a color-space conversion.

#### Native sRGB preserves background elision and opacity

The paint-input test checks that default and equivalent truecolor backgrounds are omitted, explicit backgrounds receive appearance opacity once, and foreground theme alpha is preserved without applying appearance opacity.

#### Snapshot carries per-cell colour and attributes

Verifies the parser-to-paint boundary: `Content` must carry each cell's raw colour fields and SGR flags, because a snapshot of plain strings can only ever be painted in one colour.

Feeding a bold-red-on-blue run, a true-colour underlined run, and a reset through , the test asserts each cell's `fg`, `bg`, and `flags` survive into the snapshot — named colours as named, a 24-bit colour as `Color::Spec`, and BOLD/UNDERLINE set only on the cells that carry them. It also checks blank cells still pad the row to terminal width, since the paint path indexes cells by grid column.

#### Box-drawing quads reproduce the mask

Confirms the quad reduction the GPUI overlay depends on is lossless, because a paint path that draws rectangles instead of a texture is only correct if the rectangles are the texture.

For a spread of strokes, corners, crosses, shades, and blocks, the test rasterizes  back into a flat alpha buffer and asserts it equals 's mask pixel for pixel, with no empty, transparent, or overlapping rectangle. It also pins the full block to exactly one edge-to-edge quad — the property that keeps a screen of box drawing affordable and its tiling seamless — and checks an unhandled character still falls through to the font.

#### Ligature shaping follows appearance.ligatures

Backs the Ligatures parity row at the configuration boundary: the setting must reach the `Font` the paint path actually shapes with, not merely a metrics struct.

The test builds  from an appearance block with ligatures on and off, asserting `calt` is left at the font default in the first case and explicitly disabled in the second, then checks the same feature travels on the run font for both plain and bold cells.

#### Every run carries the Nerd Font fallback chain

Backs the Font fallback parity row: omitting the chain silently falls back to GPUI's own platform font selection, which does not preserve Scribe's ordering.

Across plain, bold, italic, and bold-italic cells the test asserts every run carries the full ordered fallback list with `Symbols Nerd Font Mono` first and `Unifont Sample` absent, and that the configured `font_weight` / `font_weight_bold` and the italic style select the right variant.

#### Embedded Nerd Font survives GPUI face eviction

Backs the other half of the Font fallback row: naming the chain is useless if GPUI's `load_family` evicts the face, so the embedded asset must keep the exact shape the eviction check and the chain resolution depend on.

Parsing , the test asserts the family name is exactly `Symbols Nerd Font Mono` (the chain's first entry), that `U+006D` maps to a glyph — the property gpui `f96212f` requires to keep a face at all, added by `tools/patch-nerd-symbols-font.py` — and that the powerline and Font Awesome codepoints the visual capture relies on (`U+E0A0`, `U+E0B0`, `U+E0B2`, `U+F09B`, `U+F121`) are all covered.

#### Bundled primary terminal font

The `fonts::tests` suite checks that the default terminal font is bundled and
that an unavailable configured family never falls back to proportional UI text.

It parses all four bundled JetBrains Mono faces, checking the default config
family, 400/700 weights, roman/italic styles, monospace metadata, GPUI's `m`
admission glyph and equal advances for printable ASCII. The missing-family test retains
available user choices and canonical case, but resolves unavailable names to
the bundled primary instead of proportional UI fallback.

Both Docker images deliberately omit host JetBrains Mono.
`tests/e2e/visual/config-reload.sh` rejects contaminated fontconfig state, paints
regular/bold/italic fixture rows, requires visible text, then live-reloads an
unavailable family and requires identical grid pixels with the same client PID.
The first picture is taken once the fixture's third row has ink and the rows
have stopped changing, not after a fixed delay: taken early it showed the
prompt with the command half typed and failed the comparison.
The native workstation A/B run is recorded in
[the fresh-install report](../docs/solutions/runtime-errors/fresh-install-missing-font-and-wayland-controls.md).

#### Box-drawing cells leave the shaped text

Pins the substitution that makes the overlay authoritative: a box-drawing codepoint must not also be shaped from the font, or the glyph's bearing gaps reappear on top of the quads.

The test asserts box-drawing and block codepoints become spaces before shaping while ordinary and Nerd Font codepoints pass through, that a control character is blanked so `shape_line` can never see a newline, and that a row's blank tail is trimmed except where an underline or strikeout must still be drawn.

### Client process modes

The `client_mode::tests` suite pins that one read of the arguments decides what a `scribe-client` process does.

Each argument selects its own [[crates/scribe-client/src/client_mode.rs#ClientMode]], with the launchd slot and the relay's tracked clients parsed into it. Help, version and the first unknown argument win over every mode, and a mode argument whose payload does not parse is an unknown argument. Beside one another the modes keep the order `main` always ran them in: helpers, probes, settings, then the terminal. Only the terminal mode reports that it opens a terminal window.

### Native window backend selection

The `native_window::tests` suite checks backend selection before GPUI or session
IPC exists, preserving OS-owned controls without launcher overrides.

Only interactive Wayland terminal launches probe, and
`windowless_helper_modes_never_probe_decorations` pins that the update-restart
helper and the three launchd and relay one-shots do not, alone or beside a
terminal flag; native Wayland wins
without consulting X11; GNOME's missing decoration protocol uses a verified X11
window manager; neither path available produces an explicit refusal, not missing
controls. Re-exec preserves the executable and all arguments, removing
`WAYLAND_DISPLAY` from the new process while carrying its original value in a
private marker; that makes the next launch idempotent. Service-environment
tests recover that socket for systemd, prefer a current desktop value to an
inherited marker, and never synthesize unrelated absent variables.
Probe work has a two-second total deadline. These tests do not claim compositor
pixels: the real GNOME launch with no overrides, native controls, font fallback,
settings and session continuity is documented in
[the fresh-install report](../docs/solutions/runtime-errors/fresh-install-missing-font-and-wayland-controls.md).

### Window chrome geometry

Locks the arithmetic behind the derived startup window size, so the terminal grid and the chrome bands can never again be sized to overlap. See .

These cases cover the derivation only. That the running window really shows its last grid row and the configured top/lower rows is a display-server property, verified by `tests/e2e/visual/window-chrome-bands.sh`.

#### Tab row resolves height plus padding

Confirms [[crates/scribe-client/src/window_chrome.rs#tab_bar_height]] resolves both ends of the Settings range: 16 + 0 = 16 and 60 + 20 = 80.

Startup sizing, retained titlebar paint, lower reservations, legacy geometry normalization, and live pane republish consume this value rather than recomputing either field independently.

#### Status band resolves configured height

Confirms `appearance.status_bar_height` accepts the 8px and 48px Settings endpoints, and startup sizing grows by the same 40px at a fixed tab row and grid metric.

#### Default window size clears every chrome band

Confirms  leaves the whole grid *and*  room, which the old hardcoded 960x680 did not.

At the shipped 120x36 grid and font size 14 the derived height minus the chrome must still cover 36 rows of 18.9 px and the width must cover 120 cells of 8.4 px. The test also pins the exact shipped answer, because `120 * (14.0 * 0.6)` lands a hair above 1008.0 in `f32` and a naive `ceil()` would spend a whole extra pixel on that float noise. A degenerate font metric (zero cell width, negative line height) must collapse the grid to the minimum edge rather than producing a zero-size or negative window.

#### Startup size never exceeds the display

Verifies  shrinks an oversized request to the screen, because a window taller than the display moves the status bar off the desktop instead of off the window.

A `font_size = 72` grid asks for a window far past 1920x1080 and must come back clamped to exactly that; a window that already fits must pass through untouched; and a nonsense display report must not clamp the window below the minimum edge.

### Window opacity

Locks the `appearance.opacity` paint model — clamping, which surfaces scale, and which deliberately do not — so the launch gate's live-translucency row cannot regress into the hardcoded-opaque state that bead `scribe-38e.56` fixed. See .

These cases cover the derivation only. The composited result — an opacity edit shifting real pixels toward the desktop behind the window, live and without a restart — is a display-server property and is verified against a running window on a composited host.

#### Clamps configured opacity

Confirms  saturates out-of-range values instead of producing an invalid colour, because the config file is never validated on load.

The test drives an in-range value through unchanged, checks `1.5` and `-0.2` saturate to `1.0` and `0.0`, and checks NaN falls back to fully opaque so a malformed edit degrades to a normal window rather than an invisible one.

#### Backgrounds carry the opacity alpha

Verifies  folds the configured opacity into a theme slot's alpha and touches nothing else.

Painting a theme slot at `1.0` leaves it opaque; at `0.85` only the alpha moves while the RGB channels stay at the theme's colour, so a composited desktop blends toward the backdrop instead of shifting hue. The dedicated clamp test owns out-of-range values.

#### Already-translucent chrome multiplies

Checks that a colour which is already partly transparent keeps its relative translucency when opacity scales it, and that foreground slots are exempt.

 and  multiply a half-alpha colour at half opacity down to a quarter, matching the legacy renderer's per-cell background scaling, while  returns a foreground colour's own alpha untouched.

#### Chrome backgrounds scale, chrome content does not

Proves  makes the titlebar alpha-aware without dimming its text, satisfying the parity row's requirement that chrome backgrounds repaint alpha-aware.

Building the palette at `1.0` and `0.85` from a real theme, the test asserts the bar background, active-tab background and gradient top each scale by the opacity while their RGB stays put, and that text, separator and accent alphas are identical at both values. Out-of-range opacities clamp rather than overshooting or inverting the bar.

#### Status bar band scales with opacity

Verifies  scales only the filled band, keeping every readable element at full strength.

The test compares a theme-derived palette against its scaled copy and asserts the background alpha follows the opacity while the text, top hairline and dimmed stat-label alphas do not, then drives `1.5` and `-0.2` through the same clamp.

### GPUI Update Surfaces

Locks the transition table of  — what the server's broadcasts arm, which confirmation the CTA opens, and what the user's decision clears. See .

These cases cover the state holder only. That the running window actually receives a real `UpdateAvailable`, paints the CTA, and puts `TriggerUpdate` / `DismissUpdate` on the wire is a whole-app property, verified by .

#### Server broadcasts arm the status bar CTA

Confirms an untouched state offers nothing and that  is what arms the CTA, so a client that never heard from the server cannot invent an update.

The test asserts the default state has no version, no progress and no confirmation, then feeds one announcement and checks the version and release URL read back and the confirmation is the install variant. It then feeds `Downloading` progress and a *second* announcement, asserting the in-flight progress survives — the winit client keeps it because the server only re-announces a version it still considers installable.

#### Restart-required outranks a pending version

Verifies  raises the cold-restart modal ahead of an install offer when both apply, matching the winit `open_update_dialog` precedence.

With both an announced version and a `CompletedRestartRequired` progress state present, the resolved dialog is the restart-required kind, so the user is asked about the restart they already paid for rather than about downloading again. The test also asserts the dialog's cancel action is the secondary one, which is what makes Esc and a backdrop click safe: neither can cold-restart the machine.

#### Trigger and dismiss clear the CTA

Checks that both terminal decisions retire the CTA, so a confirmed or declined update cannot keep re-offering itself on every repaint.

 clears the version and release URL but is deliberately narrower than , which also drops progress: after a trigger the server's own `UpdateProgress` takes over the label, whereas after a dismissal the server suppresses the version entirely and even a stale `Failed` state must not linger.

### GPUI Window Lifecycle

Locks the decision table of  — when a close or quit may be sent, which acknowledgement ends the window, what a focus transition reports, and how a window list projects. See .

These cases cover the shared state machine only. That the running window actually emits `CloseWindow` / `QuitAll` / `ListWindows` / `FocusChanged` and acts on the server's answers is a whole-app property, verified by .

#### Close and quit wait for their acknowledgement

Confirms both shutdown requests are one-shot and that neither of them, on its own, ends the window — only the server's answer does.

"Kill Window" is inert until a `Welcome` names this connection's window, because the server refuses a `CloseWindow` that names any other one. Once claimed,  and  both refuse a second request, so a repeated Enter on the dialog cannot put a second frame on the wire.  stays empty until the matching acknowledgement arrives and yields the exit exactly once, and a `QuitRequested` caused by a *different* window still exits this one.

The exit and the closed latch are asserted apart, because they answer different threads. [[crates/scribe-client/src/window_lifecycle.rs#WindowLifecycle#window_closed]] must survive the drain the GPUI thread has already performed, since the IPC backend reads it afterwards to stop redialling, and it must stay clear after a `QuitRequested`: a quit-all leaves this window's sessions and its server-side identity alive, so its backend still has a window to reconnect to.

#### An unrelated close ack is ignored

Verifies  only obeys an acknowledgement naming the window this client asked to close.

A `WindowClosed` arriving with no pending close, or naming somebody else's window while ours is still pending, must leave the window running and the pending close intact — closing a live window on another window's ack is the failure this guard exists for, and it mirrors the winit client's "ignoring unexpected `WindowClosed` ack" branch.

#### A server-closed source window exits without asking

Verifies the other frame [[crates/scribe-client/src/window_lifecycle.rs#WindowLifecycle#on_window_closed]] must obey: an unsolicited `WindowClosed` naming *this* window.

The server closes an emptied source window itself when the last workspace it held moves into another window, and it sends that frame after the acknowledged commit. There is no pending close to match, so the window id is the only evidence, and refusing it would leave an emptied shell running with no sessions. Both the exit and the closed latch are asserted, since the IPC backend reads the latch after the GPUI thread has drained the exit. Before `Welcome` names this window there is nothing to match, so an early frame still closes nothing.

#### Focus reports collapse window and session state

Checks that OS activation and pane selection collapse into a single reported value, so every kind of focus movement produces the one gained/lost pair the server expects.

A window that is active but showing no pane reports nothing; focusing a pane reports a gain; re-asking with the same pane reports nothing, which is what keeps the lifecycle tick from re-sending on every poll; a tab switch reports the gain and the loss together; and a blur reports the loss even though the tab did not change. A tab switch made *while* blurred stays silent, and the following re-focus reports the pane that is actually on screen rather than the one that was focused before the blur.

#### Sibling windows are parked once and drained once

Verifies the queue of windows `Welcome` reported as still holding sessions is idempotent to park and empty after a drain, so a restart reopens each of them exactly once.

The reader parks the ids because opening a window is foreground work, and the foreground drains the queue on its lifecycle tick. A redial re-reports every window still waiting for a client, so parking must ignore ids already queued; and the drain must leave nothing behind, or the next tick would open the same window again.

#### Window list projects remote controllers

Verifies  keeps only the windows a remote peer controls and reports whether the summary changed.

Locally-controlled windows carry no controller and contribute nothing, so an all-local reply leaves the status-bar summary empty and returns `false` — no repaint. A reply that adds a controller changes the summary; an identical follow-up reply does not, which is what stops a 2 s poll from repainting the bar forever.

### GPUI remote connect picker

The picker must paint the same selection it opens. The test moves through named workspaces, a second existing window and New window, checking both the visible index and the resulting attach or create intent.

The same suite checks that pointer activation selects the clicked window, an incompatible LAN peer cannot be opened, and Tab preserves a typed address when no peers are listed. A manual target suppresses the row highlight while it has priority over the device list.

The suite drives  and  to assert the tailnet/LAN merge: a dual-reachable machine collapses to one LAN-preferred row with an "also Tailscale" hint, an incompatible-version LAN peer remains as one dimmed row, and online peers sort before offline. It then walks the step transitions through  — a manual `host:port` entry winning over the highlighted peer, a probe dialing over the row's transport, and the window step producing `Attach`/`NewWindow`  intents with feature-015 share occupancy. Finally it checks the typed failure copy for refusals, for a peer nothing answered on, which is described by the route dialed, and for a dial that never left this machine, which must not say the peer is offline, the awaiting-approval overlay swap, and the  key actions, all read back through the flattened .

### GPUI remote handshake

Locks the grammar of the dial hooks a remote-control process is launched with, without mutating process env.

[[crates/scribe-client/src/remote_dial.rs#parse_dial_target]] is held to `host`, `host:port`, the bad-port fallback and a bare IPv6 literal, and the `SCRIBE_REMOTE_WINDOW` / takeover-flag parsing to their spellings. The suite once also scripted the plaintext `RemoteHandshake` exchange a Tailscale dial made; that dial is now the mutual-TLS one [[test#GPUI Client Headless Suites#GPUI LAN dial]] covers.

### Remote windows reopen after an update

Covers the record an update leaves for each remote window it closes ([[server#Server#Updater#macOS Hot-Reload#Remote windows reopen after an update]]).

[[crates/scribe-client/src/remote_dial.rs#reopen_env]] keeps a remote window's dial variables, drops unrelated ones such as `LD_PRELOAD` and the takeover marker, and returns nothing for a client with no dial target. Saved records are claimed once: a second claim reopens nothing, and a `postinst`-style record for a local client is ignored. The record `postinst` writes is `tests/install/fixtures/remote-reopen-record`: the install harness requires the shell to produce those lines and this suite requires the client to reopen a window from them.

### GPUI lost control banner

Confirms the ported  — the transport-agnostic displaced-client state from the winit  — names the new controller and gates reclaim to Enter only.

The suite asserts the headline renders `Controlled by <device>` and that reclaim fires on `Enter` while every other key stays suppressed, matching the FR-009b banner copy and one-action reclaim obligation. A window lost with its share gets the reason for a headline and a hint that says what Enter does ([[client#Remote Control#Displaced and Lost Control#A share that ended]]).

### GPUI LAN device approval

Confirms the ported  state — the model half of the winit  — keeps the safe Decline-default focus and word-wraps the approval body.

The suite asserts Decline is the initial focus (so an unexpected prompt never silently grants trust), that focus cycles between the two buttons, and that  lists the requesting device, its trusted network, and its fingerprint words wrapped within the dialog width, adding the name-collision hint only when flagged.

### GPUI LAN chrome

Confirms  — the state the IPC reader folds every feature-014 answer into and the window renders from — hands an approval prompt to the foreground exactly once and derives actionable status feedback.

The suite is the headless half of a hand-off that spans two threads, so the take-once rule is what it asserts hardest: a parked prompt is returned by the first  and never again, so a later tick cannot raise a duplicate modal for a `request_id` already being answered, and a second request arriving before the first is raised replaces it rather than stacking. It also asserts the derived line: nothing for routine healthy state, the dormancy note with the server's own reason when the current network cannot be fingerprinted, and pending/refused dial feedback named for the route dialed.

#### Approval hand-off is take-once

A parked prompt is returned once and then gone, so the foreground tick cannot raise the same `request_id` twice.

#### A withdrawn approval never asks again

A `LanApprovalDismiss` drops a prompt still parked and names a raised one exactly once for the foreground to close; a withdrawal for a different `request_id` leaves a parked prompt alone.

#### A second request replaces an unraised one

A second `LanApprovalRequest` arriving before the first was raised replaces it, keeping at most one modal; the displaced peer is still held by the server until its own approval timeout.

#### Status line reports actionable LAN states

An unfingerprintable network yields the server's dormancy reason; routine peer counts and accepted connections add no status copy.

#### Dial status outranks the environment

A client waiting on — or refused by — a peer reports that warning, and each typed refusal maps to its own copy; acceptance renders nothing.

#### A dial is named for its route

Both routes run one dial, so its copy has to say which was taken: a failed Tailscale dial reads "Tailscale connection failed", never the local network's line.

A remote window shows Tailscale or Local network once the chosen route is accepted. A failed or unnamed dial has no transport label.

#### A new dial forgets the last outcome

Starting a dial returns its status to idle, so neither an accepted route nor an old refusal describes an attempt that has not reached its handshake.

### GPUI remote chrome

Confirms  — the state the IPC reader folds every feature-013 answer into and the window renders from — derives actionable feedback, freezes and reclaims exactly once, and bounds its automation queue.

The suite is the headless half of two cross-thread hand-offs. The displacement one is asserted hardest: a window is frozen until  returns `true` exactly once, so the key path can never start a second reclaim for a banner that is already gone, and it returns `false` when nothing was displaced so an Enter on a normal window is not mistaken for a reclaim. The automation one asserts FIFO order and the overflow rule: past the bound the OLDEST request is dropped, because the newest is the one the user just typed and a wedged window must not replay a minute of stale actions. It also asserts that healthy peer discovery is silent while missing Tailscale and severance remain visible.

#### Status line reports actionable tailnet states

An unprobed or healthy environment yields no line; a fail-closed reply keeps the actionable "Tailscale not detected" warning.

#### Severance outranks the environment

A severed link's typed reason replaces the "Tailscale not detected" line: it is the only chance the window has to say why the connection went away.

#### Displacement freezes and reclaims once

A `WindowTakenOver` stores its own banner headline without duplicating it in the status bar; reclaim clears it exactly once and is a no-op on a window that was never displaced.

#### Automation queue is bounded and FIFO

Queued `RunAction`s drain in arrival order, and an overflow drops the oldest rather than the newest.

#### A retired link keeps what is the window's

Retiring a link clears the displaced state and the severance reason and nothing else: the peers and the environment survive. Retiring the actions of an ended remote link empties the automation queue, reserved correlated slots included.

### GPUI LAN dial

Confirms  — the connecting side's `LanHello` preamble and approval gate — settles on the right  and fails closed on every malformed answer.

The TCP and mutual-TLS half needs a real peer and is covered by ; what is testable without one is the framed exchange, so these drive the preamble over an in-memory duplex. The waiting-state callback is asserted by count, because reporting it for an already-trusted device would show a "waiting for approval" state that never existed.

#### Trusted device is admitted without a pending frame

A peer that answers `LanApprovalResult { approved: true }` straight away is accepted and the waiting callback never fires.

#### Unknown device waits then settles

A peer that answers `LanApprovalPending` first reports the waiting state exactly once and then settles on the typed refusal that follows.

#### Malformed gate answers fail closed

A refusal with no reason, a frame that is not the gate at all, and a peer that hangs up before answering all collapse to `ConnectionFailure`, so no window data is ever trusted from a connection that skipped the gate.

### A redial starts from a clean connection

One connection is told everything connection-scoped, then the window redials. The next handshake must find none of it.

The test reads a `Welcome` granting all four send-gating capabilities, an agent-activity edge, a `WindowTakenOver` and a correlated action through the real reader. It then runs `serve_connection` up to its `Hello`. The capabilities are all off, the activity set is empty, input waits for the new `Welcome`, and the lost-control banner is gone. Once the connection has ended the correlated action is gone and a plain one is kept; a remote link's `Recovery::retire` drops the plain one too. See [[client#GPUI Client Spike#Session Lifecycle#Connection-scoped state]].

`a_replayed_activity_edge_relights_only_the_tab_still_working` covers what the next connection then says. Two tabs are lit when the stream is lost; after the redial neither is; a `Welcome`, a `SessionList` and one replayed `AgentActivity` edge relight that session's tab alone, so a lease that ended while the window was away is not shown.

### Reclaim redials with takeover

A displaced window is taken back by one handshake that says so. Every other handshake claims its window plainly and displaces no one.

The test drives the real `serve_connection` against a duplex peer and reads the `Hello` it opens with: an ordinary dial names the window without `takeover`, the dial a reclaim asked for names it with `takeover`, and the one after that is plain again. `redial_for_reclaim` owes a pending reclaim exactly one immediate dial, owes an ordinary ending none, and drops a reclaim whose dial never reached its handshake instead of spinning on it. This verifies explicit reclaim. [[crates/scribe-client/src/remote/tests.rs#reconnect_overlay_key_actions]] covers the cancel, retry and close actions.

[[crates/scribe-client/src/remote_connection/tests.rs#a_dropped_stream_rejoins_the_assigned_window_and_a_sever_stops_retries]] drives the remote supervisor over three duplex streams. After a drop the host still lists the old connection as occupying the window, then reports its release. Both redials must name the assigned window without takeover. The old terminal is attached before the round trip completes. Offline input is refused, stale clipboard jobs disappear, new input reaches the replacement stream and a policy sever stops retries.

[[crates/scribe-client/src/remote_connection/tests.rs#the_next_step_follows_from_how_the_attempt_ended]] is the table for the supervisor's decision: every ending, with and without a pending reclaim, before and after the window was usable, and at the retry cap. [[crates/scribe-client/src/remote_connection/tests.rs#a_window_released_before_the_link_was_usable_is_rejoined_without_a_second_prompt]] drives the case that table changed: a first link that dies before its probe reply, then a manual retry that is displaced and released at once, which must dial again without another prompt. The admission gate has its own tables: [[crates/scribe-client/src/remote_connection/tests.rs#nothing_reaches_the_dispatcher_before_one_matching_welcome]], [[crates/scribe-client/src/remote_connection/tests.rs#only_the_first_probe_reply_of_an_owned_window_waits_for_the_drain]], [[crates/scribe-client/src/remote_connection/tests.rs#an_empty_first_inventory_on_a_redial_ends_or_restarts_the_window]], [[crates/scribe-client/src/remote_connection/tests.rs#a_displaced_connection_passes_only_what_lets_the_window_leave]] and [[crates/scribe-client/src/remote_connection/tests.rs#a_displaced_redial_ends_when_its_window_is_released]]. In `main.rs`, `the_local_supervisor_decides_from_how_the_connection_ended` is the local table and `the_reader_reports_an_acknowledged_close_as_the_end_of_the_window` checks the reader gives the typed ending the supervisors stop on.

The companion tests check a silent stream, cancellation during backoff and the retry cap. [[crates/scribe-client/src/remote_connection/tests.rs#retry_of_an_unacknowledged_first_shell_uses_the_new_inventory]] checks a retry with no acknowledged shell asks for a terminal only after the host confirms the window is still empty. The regression for [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#reset_remote_outbox]] checks that queued commands cannot cross connections and that every create among them is left for the next list to retire. [[crates/scribe-client/src/lan_dial/tests.rs#check_peer_identity_rejects_a_changed_expected_device]] checks host continuity. [[crates/scribe-server/src/ipc_server/tests/session_observer.rs#silent_tcp_peer_cannot_hold_a_tls_handshake_slot]] bounds a stalled TLS handshake over loopback with a paused clock.

### GPUI window sharing

Headless tests of what a window shows about the other devices using it. A shared window names no holder, and the only input held back is in a session a phone controls.

The suite checks participant labels and the hint's expiry window alongside the cases below. Its user-visible half, that the running client renders and sends any of this, is proven by `tests/e2e/visual/share-control.sh`.

#### Roster drives the presence surfaces

A multi-participant `ShareRoster` raises the presence badge and the roster rows, with the local machine named and no row claiming control; keys pass in a shared window; a roster that drains back to one participant tears the badge down.

#### Phone control is session scoped

A key in a session a phone controls is swallowed and raises the hint naming the phone; Enter while that hint is up emits `ReclaimSession`. Other sessions, and a key aimed at no session, pass straight through.

#### Prompt is modal until answered

While a phone's request is pending every other key is swallowed, whichever session it was aimed at. Enter grants and Esc denies, each clearing the prompt.

The decision leaves as `SessionControlDecision` with `accept` true or false. A request the inventory no longer lists takes its prompt with it.

#### A guest is known by its seat

The seat `Welcome` named is a guest when another desktop owns the window. A remote alone on a sharing host can manage its window. The badge disappears when the roster drains to one, while shared sizing persists until a mode switch or reconnect.

#### Ended notice

`ShareEnded` clears the roster and leaves a transient notice that has not yet aged out.

#### Owner's view closing is announced

A roster that loses the owning machine's seat while this guest stays raises a transient notice; the owning machine's own client gets none for its guest leaving.

### GPUI local share join

Locks the  hook that decides whether this client claims a window of its own or joins one another local process already holds — the client half of the shared-pane rig ().

A full UUID (with or without surrounding whitespace) parses to that `WindowId`; empty, blank, non-UUID, and the short `Display` label (`win-1234abcd`) all yield `None`, which leaves explicit join intent false rather than failing the launch. The env read itself is not exercised — the workspace lints ban `set_var` — so the parser is called directly. Server coverage checks that a local connected-window claim assigns a different window without the bit and joins with it, while remote and takeover outcomes remain unchanged. Protocol coverage decodes a `Hello` missing the field as false.

## Workspace Move Topology Adoption

Reader-to-shell regressions distinguish authoritative workspace moves from cached reconnect echoes, preserving rendered regions and session reachability after a round trip.

### Round trips restore every requested edge

A headless GPUI regression returns a workspace at each of the four edges, both as a live arrival and after reconnect, while its tree remains in report history.

The reader parks the returning inventory, the production adoption predicate accepts it, and the pane shell restores exactly two regions at the requested edge. Both tab roots and a split child retain their session IDs, the active tab remains selected, and selecting either tab restores the correct panes and focus. The regression fails with the old history-only predicate because the returning region remains absent.

### Repeated swaps restore cached layouts

Repeated live and reconnect swap inventories keep the region count fixed while replacing the workspace identity in one slot, even when both layouts appear in report history.

The shell must render only the incoming workspace, retain the original split ratio, preserve the exact live session set, and allow the incoming tab to take focus.

### Reconnect echoes and ownership changes stay distinct

An authored reconnect echo preserves a used layout when all live workspace regions exist. An unused shell, unfamiliar tree, or missing region restores. A live tab re-file must adopt even when its layout is cached.

Ordinary metadata refreshes, source-only departures, empty inventories, and absent trees return no parked replacement. This keeps those updates from clobbering a pending arrival before the foreground consumes it.

## GPUI Workspace Drag

Pure tests in [[crates/scribe-client/src/workspace_drag.rs]] cover the complete client-local lifecycle and five-zone geometry without constructing a window.

They pin every corner's normalized nearest-edge result with horizontal tie precedence, center resolution, 4px zone hysteresis, the verified 8px arm / strictly-over-24px disarm rule including out-of-bounds delivery, preview clearing while tear-armed, target restoration after re-entry, capability-disabled arming, actionable commit selection with immediate idle reset, the shared cancel reset used by Escape/blur/disappearance, self/divider/tear/non-target no-ops, and a clean next arm. Motion tests additionally pin both requested durations under `MAX_TRANSITION`, zero duration from both `appearance.animations = false` and a truthy `SCRIBE_DISABLE_ANIMATIONS`, identical animated/static end frames, no transient layers on the zero-duration path, bounded ghost placement, and a fully inert probe while its env gate is off.

`tests/e2e/visual/drag-latency-probe.sh` is the disposable X11/Xvfb + Lavapipe measurement path. It relaunches only the isolated E2E client with `SCRIBE_DRAG_PROBE=1` and a `RUST_LOG` that names `scribe::drag_probe=info` explicitly — the entrypoint's default `scribe_server=info,scribe_client=info` filter drops the probe target entirely — creates two regions, drives a pill sweep, extracts `input_to_paint_us` from the client log, and prints nearest-rank min/p50/p90/p95/p99/max against the 16.7ms budget. It is deliberately outside suite inventory because timing from software Vulkan is evidence for the named run, not a portable CI assertion.

[[crates/scribe-client/src/workspace_transfer.rs]] tests cover sole-workspace and absent-capability no-send decisions, every typed refusal including `EnvironmentRebindFailed`, same-id timeout/disconnect retry gated by one `can_retry` predicate, first-send and retry-send failure recovery, and one-open idempotency while late or duplicate results share the ignored path. [[crates/scribe-client/src/workspace_transfer.rs#WorkspaceMoves]] adds the existing-window half: an absent capability and a stale target each refuse before anything reaches the wire, a second request cannot claim the in-flight slot, every typed `WorkspaceMoveRefusal` settles with its own message, a commit is deliberately silent because the post-move session list is what both windows adopt, and late or foreign results are ignored. Its recovery split is asymmetric on purpose — a request that never reached the writer reports a plain send failure, an admitted one reports an interrupted move and defers to the server's ledger. [[crates/scribe-client/src/workspace_drag.rs#swap_hint]] pins wording to centre targets only, with blank names falling back to the same generic sentence, and [[crates/scribe-client/src/workspace_drag.rs#move_operation_for]] pins each zone to its own insert edge or the swap. [[crates/scribe-client/src/command_palette.rs#workspace_move_entries]] pins the two deterministic rows per eligible window, the byte-identical swap explanation on the swap row alone, and the empty list a single-window desktop produces. [[crates/scribe-client/src/window_lifecycle.rs#WindowLifecycle#on_window_closed]] pins the server-initiated close: a frame naming this window exits it with no close pending, while an unnamed window and another window's id both stay ignored. Binary tests pin the claimed target's `initial_session: false`, `open_restored_window` status return, inherited target size, cursor anchoring, compositor placement, and open-failure recovery copy. [[crates/scribe-client/src/ipc_bridge.rs#IpcSink#transfer_workspace]] verifies all three correlated ids reach the ordered writer queue unchanged.

[[crates/scribe-client/src/workspace_layout.rs#WindowLayout#rearrange_workspace]] tests pin client-side lowering over the shared tree operations: edge extraction/insertion re-equalizes all region ratios; center swap preserves nested ratios and shape. Interactive split re-equalizes the same way; interactive close instead promotes the sibling and preserves unaffected ratios. Slot metadata, active tab, pane-owned payload, and source focus stay attached. Directional palette-move tests pin non-wrapping nearest-neighbor selection, no-neighbor feedback/no-op, focused-source movement, and equality with the matching drag edge. [[crates/scribe-client/src/workspace_tree.rs#WorkspaceTree#rearrange_workspace]] adds the entity boundary assertion that one successful rearrangement notifies observers once; [[crates/scribe-client/src/workspace_tree.rs#WorkspaceTree#move_focused_workspace_in_direction]] covers the equivalent palette path. [[crates/scribe-client/src/command_palette.rs#base_entries]] pins all five workspace rows as visible client-local actions. Existing titlebar drag-reorder suites remain the regression oracle for tab marker isolation and window-move behavior.

`tests/e2e/visual/workspace-drag-tearout.sh` drives workspace-pill drags under
X11/Xvfb from measured chrome and grid bounds, not a fixed window offset.
Commit `37fb3af` caused the old test drift; the `bb19b26` hypothesis is
refuted. For a 1008x741 window, production's layout-local rect is
`(504,0,504,681)` and its window-relative rect is `(504,36,504,681)`, while
the script assumed `(504,34,504,683)`. Its phase-4 press therefore became
production-local `(516,15)`: `left=12/504=0.0238` versus `top=15/681=0.0220`,
so Top wins outright. The 38136 changed pixels are `168x227`, the intersection
of the expected left third and actual top third; `zone_at` at
`crates/scribe-client/src/workspace_drag.rs:289-317` is correct and unchanged.
The script measures its top band before the split and its status band on the
standalone-pill frame, derives grid top/bottom/height, and routes every pointer
target and overlay crop through those bounds. The shared
`measure_bar_height` reports the bar's height, the first row below the bar,
so the measured grid top is the row the overlays start on. Each of the five
zone probes must change more than half of its code-derived rect. No exact
count is asserted: an unnamed workspace tints with the terminal text's own hue
and so cannot change the fully covered pixels of the prompt under it, and that
number varied between runs. Before its delayed standalone
pill receives a tab, it uses that pill's measured span to guard an ink-free
post-pill titlebar patch, and crosses the native move threshold while asserting
and restoring the X11 window position. The wire tap holds that tab back for 3s,
nothing slow runs before the press, and the tree must still show the region
without a tab once the gesture ends. Wire/tree oracles cover swap, all edge
inserts, horizontal corner ties, Escape and disappearance cleanup, PTY
isolation, standalone-pill rendering, and exact tear-out preservation. The matching
`tests/e2e/visual/workspace-drag-palette.sh` drives every directional action
and tear-out from the command palette without pointer input. These scripts and
`tests/e2e/visual/workspace-ipc.sh` call the checked-in, network-free
`tests/e2e/visual/workspace-tree-oracle.py`: IPC keeps its latest-client-report
leaf-count contract, waits for a serialized-message substring with its requested
bounded timeout, and reads fields from the first matching post-reset frame;
pointer tear-out keeps source-collapse plus any exact atomic target report, and
palette keeps its final exact target-leaf contract.

`tests/e2e/visual/workspace-cross-window.sh`
(`just e2e-visual-workspace-cross-window`) waits for the initial mapped window,
then creates its sibling. It keeps the text contract split at the right boundary: shared unit coverage pins
the centre sentence and edge-text absence, while the visual recipe proves the
palette's edge/swap rows and measured X11 pointer edge/swap reach the matching
wire operations with no replacement session. Two round trips return a workspace
to its exact original layout while that layout is still cached by the destination.
The moved session is focused by UUID before each palette action, avoiding
wrapped directional focus selecting the wrong region. Each return must produce
a matching client `ReportWorkspaceTree`, not merely a successful server result
or `SessionList`, proving the receiving UI adopted it.
The script also holds a sibling preview over the centre of the target's left
region through Escape and blur, requiring neither a `MoveWorkspace` nor a
`TransferWorkspace` on either cancellation. The window's own centre is the
divider between the target's two regions, where no sibling resolves and the
drag arms a tear-out instead. Escape goes out without `--clearmodifiers`,
which releases a held button before the key and so drops the workspace rather
than cancelling the drag. Each split wait and wire lookup is checked where it
runs, before `read` splits its output: `read` succeeds on an empty
here-string, so a guard placed after it could never fire.

Wayland proof is palette-only: launch two windows under nested Mutter, use the
same palette edge and swap rows, confirm both `WorkspaceMoveResult::Moved`
frames and post-move trees, then verify Escape/blur leaves no stuck palette or
preview. Do **not** perform or claim a cross-window pointer drop there: Mutter
is only the non-pointer checklist (two windows map, palette rows appear, edge
and swap commit, Escape/blur clean up, and no pointer-support assertion).

The native AppKit delivery probe run `32667985883` predates the feature. The
post-implementation AppKit attempts `32681212383`, `32683626572`,
`32684587908`, `32685531097`, and `32686590501` did not reach a shipped pill
drag marker; macOS pointer coverage is deliberately not claimed. See
`specs/029-workspace-drag-tearout.md` for failure signatures and the retained
platform boundary.

## GPUI Pane Dividers

Covers pure divider geometry in , live overlay wiring, and drag-resize math. `tests/e2e/visual/pane-workspace-layout.sh` drags the real divider and asserts both grids re-lay.

### Horizontal split divider is a centered vertical line

A side-by-side (`SplitDirection::Horizontal`) split produces one 1px-wide vertical divider centered on the boundary between the two child rects, carrying the first subtree's leaf as its `first_pane`.

### An outer divider resizes its own split

When a split's first child is itself a split, dragging the outer divider changes the outer ratio and leaves the inner one alone, and the inner divider still resizes only the inner split.

Both dividers share the same `first_pane`, so each also carries a `second_pane` from its other side and [[crates/scribe-client/src/layout.rs#LayoutTree#set_ratio_between]] matches the one split that has the pair on opposite sides.

### Vertical split divider is a centered horizontal line

A stacked (`SplitDirection::Vertical`) split produces one 1px-tall horizontal divider centered on the boundary, spanning the full width and honoring the split ratio.

### Nested splits yield one divider per split node

A tree with an outer split whose second child is itself a split emits exactly one divider per internal split node, so every resize boundary is hittable.

### Hit test honors 4px tolerance

 matches a mouse within the  4px band around a 1px line and misses beyond it, so thin dividers stay easy to grab.

### Drag maps position to clamped ratio

 captures the parent extent and origin, and  maps a drag position to a `[0.1, 0.9]`-clamped ratio so a resize can never collapse a pane.

### Drag on degenerate parent extent falls back to half

A drag whose captured parent extent is zero returns a neutral 0.5 ratio instead of dividing by zero, keeping the layout stable during a zero-area transient.

## GPUI Workspace Dividers

Covers live workspace-region divider rendering, pointer routing, grid resize, and persisted ratio reporting in the GPUI client.

### Hover cursor follows split axis across hit band

Side-by-side regions use GPUI's left-right resize cursor and stacked regions use its up-down cursor across the same 4px-tolerance target as drag hit-testing.

### Live drag resizes regions

Dragging the outer divider between workspace regions republishes both pane grids and reports the changed ratio so the layout persists.

## GPUI Split-Scroll

Covers the split-scroll live-bottom logic in  — eligibility, pin sizing, cursor-anchored translation, logical-line alignment, and viewport geometry — the AI-pane pinned-prompt behavior ported renderer-independent from the winit client.

### Eligible only for scrolled AI panes on the normal screen

 activates only when the pin is enabled, the pane runs a supported AI provider, the view is scrolled up, and the pane is on the normal screen — never on the alternate screen, encoding the alt-screen exclusion.

### Pin rows fit the AI prompt block or clamp on tiny screens

 reserves the AI prompt block height when the screen has room and clamps to a `MIN_PIN_ROWS` floor and `screen - MIN_PIN_ROWS` ceiling on small screens so the top portion never vanishes.

### Cursor-anchored translation keeps the prompt visible

 shifts live cells so the cursor row lands on the last screen row, keeping an AI tool's prompt visible in the pin even when it draws in the upper half, and saturating to zero when the cursor is already at or past the bottom.

### Geometry stacks top divider and pinned bottom

 stacks a scrollback top portion, a 1px divider, and a pinned bottom of the requested height, docking the jump-to-bottom chip inside the top portion where  resolves it.

### Jump controls clear the scrollbar and hide in tiny panes

`jump_button_rect` keeps the 30px square control clear of the expanded overlay
scrollbar and returns nothing when a pane cannot contain it safely.

### Pin height clamps to the content rect

A pin height larger than the content rect collapses the top portion to zero rather than overflowing, so an oversized pin request stays inside the pane.

### Pin alignment absorbs soft-wrapped logical lines

 expands the pin upward across `WRAPLINE`-flagged rows so the split never starts mid-way through a soft-wrapped logical line, and leaves the requested rows unchanged when there is no wrap.

## GPUI Terminal Viewport

Unit tests for the live client's terminal viewport —  and the pointer mapping in  — proving the snapshot honours the display offset, the split-scroll pin, the vi cursor, and click-to-cell resolution.

These are the reachability tests for : the pure modules already had unit tests, so what is asserted here is that the *running* client's snapshot and pointer path actually consume them.

### Content anchors expire after a content change

[[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#content_revision]] advances when PTY bytes are fed, a viewport scroll moves, or the grid resizes; reads and selection-only state stay stable.

[[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#anchor_at]] stores a clicked cell as an absolute row and column at that revision, and [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#revalidate_anchor]] maps it back only while the revision still matches. Focused unit tests prove every trigger, stable non-content operations, a valid round trip, and stale delivery refusal.

### Scrolling paints scrollback and returns to the live bottom

 moves the display offset and rebuilds the snapshot from it, so a paged-up viewport paints scrollback rows; scrolling past the oldest row reports no movement, and `Scroll::Bottom` restores the live tail.

### Prompt marks anchor and scroll in absolute rows

 reports the history size, screen height, and cursor cell a mark is anchored by,  names the viewport's top row in the same absolute space, and  lands on a given row, reporting no movement when it is already there.

### Scrollback trim drops rows and shifts marks

 really removes the display grid's oldest rows and reports the drop, and  applies it to the marks.

The surviving top row is the one after the cut rather than a renumbered original, anchors below the cut shift down, anchors inside it are retired, and a trim that keeps everything the grid already holds is a no-op.

### A full ring counts the rows it evicts

A grid with eight rows of scrollback is fed past its capacity. It still holds eight rows, and [[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#evictions]] reports exactly how many left the top.

That holds for one frame far larger than the ring's headroom, because the frame is parsed in steps. An explicit trim is not counted, and two grids never share an id.

### Marks follow their rows after the ring saturates

A prompt is marked, more output fills the ring, and the stored row is shown to have drifted onto a later line. Settling the marks against the grid puts it back on the prompt's row.

A second prompt lands in the same space as the first, and the first mark is retired once its row leaves the ring.

### An uncountable eviction retires every mark

A run of whole-screen scroll sequences fills the ring inside one parse step, so rows leave before they can be counted. The marks recorded before it are all retired.

### A synchronized update is counted through a full ring

A 600-line synchronized update is replayed through a full 2000-row ring in the one step that ends it. The count is exact and a mark recorded before it is still on its row.

The same holds for a short frame that leaves the alternate screen and then scrolls 600 rows. An update larger than the whole ring retires the marks it evicted, which pins the fallback: marks are dropped, never misplaced.

The widening is capped. A 2,500-row replay through a full 6,000-row ring is counted exactly; a 3,000-row one fills the ring and retires the mark although its row is still held.

### A timed-out synchronized update is trimmed and counted

An update that never ends is replayed when it times out. The history is back at the configured size afterwards, with or without scrollback, and the rows it pushed out are counted.

### The viewport and the vi cursor stay inside the history

With the viewport scrolled to the oldest row and the vi cursor on it, output through a full ring leaves both on the oldest surviving row, and the cursor can still move.

A scroll inside a region below the top row does not push the display offset past the history.

### A live drag survives output through a full ring

A selection being dragged while output streams through a full ring keeps its range: the counted trim does not clear it the way an explicit trim does.

### Link lookup follows the scrolled viewport

[[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#link_at]] resolves a viewport cell onto the URL, path, or OSC 8 span painted there, and keeps answering for what is painted there *now* after the grid moves.

A URL and a relative path on adjacent rows come back as different [[crates/scribe-client/src/url_detect.rs#SpanKind]]s carrying their exact row segments, because the two open through different routes and only one of them is resolved against the pane's CWD; the words beside them resolve to nothing. Both lines are then pushed into scrollback and the viewport scrolled back one row, so the same viewport row paints different content: a cache that outlived the scroll would hand back the link that used to be there, which is the failure the [[client#Client#URL Detection#Ctrl+Click in the GPUI Client|make_content invalidation]] exists to prevent.

### Split-scroll pins the live rows under the scrollback

With the eligibility gate open,  makes the snapshot's trailing rows read the live screen anchored on the shell cursor while the rows above stay at the scrolled offset; closing the gate restores one contiguous region.

### A pinned row repaints when its line changes

Output on a live line below the scrolled viewport repaints the pinned row that shows it, keeps the other rows' identity, and leaves the viewport scrolled where it was.

Alacritty's damage iterator drops such lines, so reusing rows on its word alone would leave the pin stale. A pin reaching above the oldest line repeats that line, so a history trim, which damages nothing, must repaint it.

### Mirror history is reread only when its lines may have changed

A one-row edit keeps every published history row's identity; a scroll, and a history cleared and refilled in one frame, publish the new rows.

The refill leaves the history size and eviction count as they were, which is why rows are not cached by absolute line. Overwriting a wide character that wrapped onto the top live line also refreshes the newest history row, whose spacer flag changes without damage.

### A selection inside the pin highlights the row it copies

With the pin up, a word selected on a pinned row is highlighted on that row, and a drag from the last scrolled row into the pin paints only the two rows that show a selected line.

The plain `row + display_offset` projection painted a pinned selection four rows lower, over text it did not copy, and painted nothing for the last pinned row.

### The pin keeps the live cursor a composition target

[[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#cursor_placement]] reports the live rows: the whole viewport at the live bottom, none while plainly scrolled, and the pinned rows while split-scroll is up.

The pinned cursor resolves to the last painted row, so the IME overlay and the candidate window have a target there. A pin that would start above the oldest line starts below the rows that show no line of their own.

### Viewport rows map to grid lines and back

[[crates/scribe-client/src/viewport.rs#ViewportMap]] is checked for a plain scrolled viewport, a pinned one, and a pinned one whose two halves show the same line.

A line behind the pin is on no row, a pinned line is on its pinned row whatever the offset, and a line both halves show is on two rows.

### Vi mode publishes a cursor the paint path can draw

Toggling vi mode publishes a viewport-space cursor on the snapshot, a motion moves it a row, and leaving vi mode clears it — which is what makes the keyboard cursor visible to .

### Smart selection resolves through the scrolled viewport

 resolves a viewport cell against the display offset before matching, so a rule still matches text that has scrolled into history; blank space yields no actionable candidate.

### A repaint clears a selection but not a live drag

A line selection survives output that lands while a drag is still building it, then clears once the drag ends and a stale-content repaint lands over the same rows.

[[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#begin_selection]] sets the drag guard; pi's `collapse` control produces the redraw as an unmodified click a mouse-tracking application claims before it reaches the client's own selection gestures. `selection_text()` returns `None` after the repaint rather than the new text now painted over the old range, which is also what proves the `copy` chord and context-menu Copy cannot hand back stale text.

### A scrollback trim drops a selection it can no longer address

A selection anchored on the oldest surviving scrollback line is dropped outright when a trim actually removes rows, rather than being shifted to track them.

[[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#trim_history]] clears it because alacritty's `Line` addressing has no notion of a row that no longer exists — a selection left anchored above the new history floor would index past the ring buffer's surviving length on the next read.

### The display ring follows the configured scrollback

A display grid built with a scrollback capacity keeps exactly that many rows of history, below or above the grid library's default, and a trim regrows the ring to that capacity.

[[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#set_scrollback_lines]] changes it live: a shrink drops the oldest rows, reports the count and clears the selection, and a grow drops nothing. At the window level the configured `terminal.scrollback_lines`, clamped to the shared maximum, reaches panes minted afterwards and panes already live, and a shrink shifts a live pane's prompt marks by the rows it dropped.

### A resize drops a selection it can no longer address

A line selection ending on the last column is dropped outright when the pane loses columns, and a live drag is dropped with it, both on a local resize and on the reshape an authoritative rebuild performs.

[[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#resize]] clears it because the range is in the old geometry: narrower rows no longer have the cell it ends on, and the grid's indexing panics past a row's length.

### A parser sync timeout clears a selection

A selection made over a row while a synchronized update is held back is dropped when the update's timeout flushes the held bytes over it.

[[crates/scribe-client/src/terminal.rs#DisplayOnlyTerminal#flush_parser_sync_timeout]] repaints the grid without a committed frame, so it applies the same rule as a repaint.

### A parse in flight blocks neither the registry nor a paint

Holding one pane's stream lock — standing in for a batch mid-parse — leaves the registry free for another pane's batch and leaves both panes' published projections readable, including the busy pane's.

This is the regression guard for the parse being off the registry lock: if a paint-path read ever reached back through the stream instead of the projection, this test would deadlock rather than fail quietly.

### A moved grid area asks for a republish

 reports `true` for the first measurement and for every rect that moved or resized, and `false` for an idle repaint of the same rect.

That is the gate which turns a measured band into exactly one deferred republish — never none (the stale-render defect) and never one per frame (a `Resize` storm).

### Pointer positions lower onto grid cells

`cell_at` divides the pointer offset by the live cell metrics to name a row and column, and returns nothing outside the grid rect so a click on the titlebar or status bar can never resolve to row 0.

### The jump chip follows every scrolled pane

`hits_jump_chip` re-derives the paint geometry and accepts a point only while
that pane has a nonzero display offset. A split pane uses its scrollback top
portion; an ordinary pane uses its bottom-right canvas corner.

At the live bottom and on a tiny pane it stays inert. The hover and pressed
states brighten the terminal surface and border while preserving the accent
icon. The visual mouse-reporting phase first parks the pointer on the chip,
returns to the live bottom, then scrolls back with keyboard input and compares
the stationary-pointer paint to the idle paint after moving away; this catches
the edge-triggered cache going stale until motion. It then enables DECSET 1003,
moves one pixel onto the control to prove all-motion reporting is live,
snapshots the wire, moves one pixel while the button is held, and requires zero
`KeyInput` growth before the control reaches offset zero.

### Keyboard jump activation stays out of the PTY

A focused jump control survives the window's focus-repair render, then Space
activates it exactly once without encoding a byte for the terminal root. The
post-scroll render removes the control and restores terminal focus.

### An unclaimed control survives the focus-repair render

A control matching none of the retired six-slot claimants keeps focus across
a repaint: `ensure_focus` now asks whether the rendered frame's root
structurally contains the focused element, not a fixed claimant list.

## GPUI Mouse Reporting

Golden byte-capture and decision tests for  — the X10 / SGR-1006 encoders against the captured legacy fixture, and the pure gates the live pointer path consults around them.

The encoder half is the US1 correctness oracle described in , including `sgr-1006-motion-no-button` at 4,7 and `x10-motion-no-button` at 0,0: both use no-button base 3 plus the motion bit (Cb 35). The decision half exists because the shell's event handlers hold no policy of their own: everything they branch on is one of the functions below, so a wrong branch is a failing unit test rather than a silent behaviour change nobody can see without a mouse.

### Wheel routing orders its three consumers

 gives the wheel to a mouse-tracking application first, on either screen buffer, and otherwise to the client's own scrollback.

Mode-1007 cursor keys are the fallback only on the alternate screen with alternate scroll on — the winit client's priority order exactly.

### Wheel deltas convert to signed rows

 passes GPUI's already-scaled `Lines` notch through as three rows and divides a trackpad's `Pixels` delta by the row height.

Sub-row travel rounds to zero rather than to a phantom row, a degenerate row height drops the event entirely, and the sign inverts only when `natural_scroll` is on.

### Alternate scroll sends one cursor key per row

 emits one CUU per row backwards and one CUD per row forwards, and nothing at all for a zero delta, so a pager under mode 1007 scrolls by the same amount the viewport would have.

### Shift takes the pointer back from a tracking application

 forwards a button event only while the application tracks the mouse and Shift is not held, so the universal text-selection override works inside vim and tmux and an untracking pane never forwards anything.

### Scroll direction follows the signed row delta

 maps a positive row delta to button 64 and a negative one to button 65, and the resulting SGR sequences match the golden fixture's, so a wired wheel is byte-identical to the winit client's.

## GPUI Command Scrollbar

Covers the bespoke command-mark scrollbar in  — thumb geometry, fade/hover-widen animation, click/drag scroll math, and command-status tick placement with trim-shift — the renderer-independent core the GPUI paint path lowers onto quads.

The running client's use of that core is asserted separately, in .

### No scrollback yields no thumb

 returns nothing and  never matches when the pane has zero scrollback rows; even pulsing the fade for a wheel action cannot make the empty pane paint an overlay.

### New tab wheel stays hidden

The visual scrollbar E2E creates a real tab, wheels it before any switch or generated history, and requires offset zero plus an unchanged right-edge strip; it then returns to the harness pane and proves real history exposes the thumb.

### Hover is level-triggered off the idle tick, not motion

[[crates/scribe-client/src/main.rs#TerminalView#update_scrollbar_hover]]'s hit-test is a level condition over live metrics and pane rects, not an edge to latch once on motion, so the visual scrollbar E2E's phases 7-10 drive both directions a motion-only sweep left stale.

Phases 7 and 8 run in source order right after phase 1, ahead of phase 2's own OSC 133 records — that gap is the only point where `$SESSION`, the shared pane `scribe-test send` can reach, still has zero scrollback; the PASS/FAIL text keeps the phase-7/8 numbers from the acceptance criteria even though phases 2-6 print first.

STALE-FALSE (phase 7): with `$SESSION`'s own scrollback still zero, the pointer parks inside the hit zone and `scribe-test send` grows real history over the wire, so no client-side input event of any kind — mouse or keyboard — ever reaches the client. The right-edge strip has to change by at least `THUMB_DIFF_MIN` with no intervening `MouseMoveEvent` at all, which only the idle tick's re-run of the hover pass can produce.

Every park coordinate is derived from the card insets rather than measured from the window edge, because the hit zone is anchored to the *grid's* right edge: an edge pane card keeps `PANE_CARD_MARGIN` to the region edge, draws `PANE_BORDER_WIDTH`, and insets `PANE_CONTENT_PADDING`, so the grid ends 17px short of the viewport and a pointer parked 6px in sits outside it, where [[crates/scribe-client/src/main.rs#TerminalView#pane_at]] rejects it before the scrollbar is hit-tested at all. A split's inner edge keeps `PANE_GAP_HALF` instead of the outer margin, so it has its own offset. The rect [[crates/scribe-client/src/main.rs#TerminalView#publish_pane_sizes]] logs is what confirms those offsets against a running client.

Every phase that expects a thumb has to overflow its pane, not merely fill it, because [[crates/scribe-client/src/scrollbar.rs#hit_test_scrollbar]] refuses outright while `history_size` is zero. A split keeps the window's full height, so the split phase needs the same filler the parked-pointer phase uses; a pane holding ten lines of a thirty-four row grid has nothing to scroll and reveals nothing however the pointer is parked.

The suite runs under `just e2e-visual-scrollbar`, which sets `SCRIBE_SHARED_PANE=1` so `scribe-test` writes into the very pane the client paints. Run through the plain visual recipe instead, the injected output lands in a session the client never displays: hover resolves and the geometry checks out, but `history_size` stays zero and every thumb assertion fails as though hover were stale.

STALE-TRUE (phase 8): with hover still live from phase 7, the pointer moves straight out of the platform window through the same hit zone that set it. Past the 1.5s idle delay plus the 0.3s fade ramp the strip must be back at the phase-1 rested baseline, proving the grid band's `on_mouse_exit` listener cleared `PointerState::last_position` and the next idle tick's hover re-run cleared `hover` in turn — `tick_fade_at` no longer short-circuits to full opacity forever. A further pair of captures across another idle window has to stay pixel-stable, which is the black-box proxy for "a rested window does not repaint on the idle tick."

Two controls guard the fix against regressing the paths that already worked, run after phase 6 once `$SESSION` no longer has zero scrollback to offer: phase 9 opens its own tab — its session id is client-minted and unreachable by `scribe-test send`, so typed keystrokes fill it instead — and proves ordinary motion into the hit zone still reveals the bar with no prior scroll; phase 10 splits that same tab's pane and proves both the left pane's inner edge (against the shared divider) and the right pane's outer edge reveal on hover, since a split moves each pane's hit zone exactly the way a resize or a pane close does.

### Thumb sizes and positions from the viewport

`compute_thumb` sizes the thumb from the visible-to-total row ratio (floored at ) and positions it down the track from the display offset, right-aligned inside the pane with the fixed inset.

### Track click maps to a scroll offset

 maps a click at the track top to the oldest scrollback and a click at the bottom to the live view, with mid-track clicks landing part-way up the history.

### Drag maps vertical delta to offset

 converts the vertical drag delta from the captured start into a new display offset — dragging down scrolls toward the live bottom and dragging up toward the top of history.

### Hit zone widens the right edge threefold

`hit_test_scrollbar` accepts points inside a `3x`-width band anchored to the pane's right edge (the  padding) and rejects points left of the band or above the track top.

### Thumb hit test tracks the thumb rect

 matches only points inside the computed thumb rectangle, so a point elsewhere on the track (for click-to-jump) is distinguished from a point on the thumb (for drag).

### Command ticks colour by status and shift with trim

`build_scrollbar_render` colours each tick by its  — theme green for success, red for failure, neutral for unknown — orders them by `abs_pos`, and re-places them after a trim shifts positions.

### Stale mark position clamps inside the track

A mark whose `abs_pos` is stale (larger than the post-resize history) clamps to the track bounds so it never renders outside the scrollbar, absorbing the transient between a resize and the next trim shift.

### Invisible scrollbar renders nothing

`build_scrollbar_render` returns `None` while the fade opacity is zero, so a rested scrollbar emits no thumb or ticks even with scrollback and marks present.

### Fade idles then fades over the configured windows

 holds full opacity through the 1.5s idle delay after a scroll, ramps opacity down across the 0.3s fade window, and settles to invisible past it.

The same check verifies the scheduler rests after the final clearing frame, stationary hover has no deadline, and reduced motion waits for expiry then hides immediately instead of interpolating.

### Hover holds opacity and widens the thumb

`on_hover_enter` pins full opacity and clears the fade timer; `build_scrollbar_render` retargets the width wider and `tick_fade_at` lerps the display width toward it, while `on_hover_leave` re-arms the fade and relaxes the target.

### Mark colours fall back without an ANSI palette

 reads the theme's ANSI green (index 2) and red (index 1) for the success/failure tick hues, so themed palettes drive the tick colours directly.

## GPUI Font Zoom

Covers the runtime font-zoom math in  — the in/out/reset point delta the GPUI shell applies over the configured font size, isolated so clamping and the size floor are verifiable without a window.

The remote opener inherits the calling window's zoom until an explicit remote edit or reset. A burst of zoom steps in a shared GPUI pane must report sizes without changing the authoritative grid or queuing snapshot requests. The server tests interleave ten resize and input reports on a real PTY, check both viewers' final geometry, and verify that a replay precedes any echo it does not contain.

### Zoom steps clamp to the point range

Repeated  and  calls saturate at the `+7` / `-7` point bounds rather than overflowing the level.

### A restored level is clamped, not trusted

[[crates/scribe-client/src/zoom.rs#ZoomState#at_level]] clamps a level read back out of a window's geometry record into the same `-7..=7` range the live steps saturate at.

The record is a TOML file a user can put any `i8` in, so a hand-edited or truncated one must not restore a window to a size the chords could never reach. What it restores is a delta over the configured size, which is what keeps a later `appearance.font_size` edit rebasing the zoom instead of being overridden by it.

### Reset returns to the configured size

 returns the level to zero so  yields the unmodified configured size.

### Effective size applies the delta and honors the floor

`effective_font_size` adds the zoom delta to the base size and floors the result at the 6pt minimum so extreme zoom-out still renders legible cells.

## GPUI CI Run Bar

Pure model, state, palette, geometry, and sink tests cover the collapsed band and expanded job trace without constructing a live window.

### Every aggregate state has a non-color signifier

Queued, running, passed, failed, cancelled, and stale models pair a distinct glyph with a word, expose the same word to accessibility, and leave repeating motion only on a fresh running state.

### Head-qualified clears preserve newer runs

A clear removes its repository snapshot only when the named head matches, so a delayed clear for an older run cannot erase its replacement.

### Concurrent heads stack

A new head retires the root's finished heads but never a run still going, keeps the newest head first without reordering on refresh, and stops at three stacked bands by dropping the head tracked longest.

### Stacked bands slice one region strip

A stack budgets headers before job rows. The strip clips to the space after local tabs and the terminal floor. If even a row cannot fit, the stack itself scrolls; a region with no available space has no strip.

### Owner actions stay local

The owning model carries its trusted GitHub run URL, while a shared viewer has no host URL and resolves to read-only chrome.

### Owner action identities are region-scoped

Open and dismiss controls derive distinct GPUI element identities from each region's full workspace UUID and the band's head SHA, so neither simultaneous regions nor bands stacked in one region can collide.

### Long traces keep actionable cells

A trace beyond six workflows keeps at most five failed or active cells in input order and reports the hidden count. When none qualify it shows the first five names beside the count.

### Crowded cells wrap onto balanced rows

A pure fit/model regression checks a 40px single row, a 68px two-row grid, single-column fallback, and the hidden-workflow counter's slot.

For 90px cells with 18px gaps, six slots occupy one row at 700px available width and three columns by two rows at 400px. Five slots stack at 100px; zero available width still yields one column, and zero slots retain a one-column, one-row layout. A retained running workflow plus the `+N more` counter consumes two slots.

This test does not exercise live font shaping or terminal resizing after wrapping. Visual verification must narrow and widen a CI-bearing region with long names, owner/viewer chrome, and an expanded panel, checking aligned tracks, truncation, neighboring regions, and the three-row terminal floor.

### Theme drives every band color

The palette derives its background, text, semantic status colors, and opacity from the active terminal theme instead of fixed mockup colors.

### Band reflows only its workspace region

The single-row geometry fixture reserves 40px, keeps the owning region's x and width, shifts its content by that height, and leaves neighboring regions unchanged. Wrapped heights are covered separately by the fit/model regression.

### Dismissal carries repository and head

The ordered IPC sink emits `DismissCiRun` with both the repository root and visible head so the server can validate and synchronize the gesture.

### Shared minute grid and non-color job cues

Expanded jobs share minute positions and expose workflow, current step,
elapsed time, glyph, and state word. Running motion freezes for stale state. Long runs retain a bounded number of ticks.

### Detail snapshots follow current head

The client ignores details for an older head and drops obsolete workflow IDs on a same-SHA replacement, including late replies. A matching clear removes all jobs.

### Detail interest carries open state

The ordered IPC sink emits root, head, and the exact open/closed boolean. Shared regions send one open and a final close. A reconnect restores demand after replay and a failed panel can be retried.

### Detail harness parses both interest values

The Docker driver accepts explicit true and false interest values instead of
treating the option as a presence-only flag.

### Job requests follow open panels

Docker drives a real push through the production watcher and offline GitHub
fixture. Its request log stays free of jobs while closed, gains jobs only after
open, and stops gaining them after close.

### Expanded trace visual and keyboard toggle

Visual Docker opens the collapsed band with a pointer, injects three timed job
states, captures the expanded trace, then closes it with one Space.

The first job passes after one minute on a four-minute axis. A sample beyond its label must show the green bar across that interval. This catches rows that shrink to their labels despite a full-width axis.

After a short settling interval, the wire oracle requires exactly one new
close interest, no new open interest, and no terminal Space byte.

## GPUI Beads Editor Input Spike

A headless GPUI window proves the proposed Beads editor can own native text
input inside the terminal window without leaking any armed key to the PTY.

### Focused editor owns the key path

The test focuses a minimal entity, registers its `ElementInputHandler` during
paint, and proves armed keys never enter the terminal encoder.

Printable, Enter, Escape, and Ctrl-C keys all take the editor branch. The
entity receives text while the real encoder records nothing; restoring
terminal focus makes the next printable key encode normally.

## GPUI Beads Inline Editing

Production editor state and routing tests pin when text applies, cancels, stays
in the active passage, or repaints from persisted detail.

### Enter commit matrix

Enter applies a title, plain Enter remains text in multiline passages, and
modifier-Enter applies multiline text.

### Pointer activation keeps a collapsed caret

Clicks at the beginning, middle, or end of a rendered passage create a
collapsed native selection so the next replacement preserves unrelated text.

### Pointer drag updates the native selection

A real mouse-down, move, and mouse-up sequence selects text across a literal
newline and reports the resulting non-empty range through native input.

### Pointer release outside extends the native selection

`pointer_release_outside_extends_selection_to_both_text_edges` releases a real
drag beyond each horizontal edge and proves the native UTF-16 selection reaches
zero or the full source length before the gesture ends.

### Active truncated fields retain the full native layout

`active_truncated_fields_keep_full_logical_layout` activates narrow, long Title
and Spec fields and proves logical-end bounds and pointer indexing resolve the
full source rather than the inactive ellipsis.

### Literal newlines produce distinct native caret bounds

The shaped multiline layout maps carets before and after a literal newline to
different visual lines for native candidate-window placement.

### Inserted text refreshes native layout

Typing after pointer activation redraws the draft and maps the new end offset
through that current layout instead of the activation snapshot.

### Marked composition refreshes native layout

IME marked text redraws the draft and maps its new end offset through the
current shaped layout.

### Editor visual feedback

The visual range matrix pins caret, selection background, marked underline,
and overlapping selection-plus-marked styles.

The live pointer checkpoint moves the caret and selects the title, then
compares bounded image crops before replacing the selected text.

### Keyboard activation enters the shared editor

Tab focus followed by Enter or Space and an intervening render arms the same
window-scoped native input owner as pointer activation. Focus repair cannot
consume the control key.

### Accessible click enters the shared editor

An AccessKit Click action arms the same window-scoped native input owner as
pointer and keyboard activation.

### Active title Enter commits through the shared input

An Enter press while a title is active reaches the shared input handler and commits its draft instead of re-running field activation.

### Grapheme-aware deletion

Backspace and Delete move across one Unicode grapheme at a time, so emoji and
combining marks cannot be split or erased as a whole draft.

### Grapheme-aware cursor navigation

Arrow selection, explicit select-all, and pointer drag keep their caret ranges
on Unicode grapheme boundaries.

### IME ranges preserve adjacent graphemes

Platform replacement and marked ranges keep exact valid character boundaries,
so replacing only a combining mark does not delete its adjacent base letter.

### Passage changes commit drafts

Arming another passage emits the changed field's typed write and seeds the new
passage with its saved value.

### Repeated clicks preserve drafts

Clicking the passage already being edited keeps its unsaved text instead of
applying and reopening the server value.

### Escape cancels editing

Escape drops the active draft without producing a write, leaving the next
Escape available to close the panel.

### Text fields map to typed writes

Every editable text passage maps its draft to the matching typed protocol verb.

The matrix covers title, description, acceptance, notes, design, spec-id set,
and spec-id clear without deriving expectations from the implementation.

### Applied edits wait for persisted detail

An applied edit sends one guarded write and leaves the loaded value visible until fresh detail arrives.

The result requests uncached detail. Only that reply replaces the rendered
title, so the client never treats its draft as persisted state.

### Failed edits retain persisted detail

A failed edit leaves the loaded value intact and uses the existing panel failure notice.

No detail refresh is requested for a rejected write because the server reports
that nothing committed.

### Edits behind an unfinished write wait their turn

A comment and a title committed while a claim is in flight are sent one at a time, in that order, each only after the write before it settled and fresh detail arrived.

Each carries the status and assignee from that fresh detail, not the ones loaded when it was typed, and closing the panel in between loses neither.

### An edit that cannot be sent says so

A waiting edit whose issue turns out closed, whose reread is never answered, whose region is retired, or whose server stops accepting writes shows the comment's failure toast and sends nothing.

A draft committed after its region's panel went away does the same. The toast survives the frames that prune the region, and the window hangs a closed region's toast in the focused one.

### A lost edit's notice waits its turn

Two edits lost on one issue, then a success on the issue the panel moved on to, still show both failures, one after the other: the success takes down only its own toast. Opening another issue leaves a failure up too.

### A close leaves another issue's panel open

A close applied to one issue while the panel already shows another keeps that panel, and still offers Undo for the closed issue.

### A reconnect asks for lost detail again

After a reconnect, a panel still loading asks for its issue again, and one that was navigating asks for the issue it was heading to.

## GPUI Status Bar

Unit tests for , the ported window-status-bar segment model, proving connection/pane feedback and every parity segment (command/env glyphs, sparklines, labels, remote/share surfaces, update CTA) builds correctly without a live window.

### The config-fallback mark covers the window's own fallback

The status bar shows one warning mark while this window is on the client's fail-closed settings, the same mark the server's fallback notice uses.

With only the window on its fallback the tooltip is one line carrying the window's reason and what is restricted; with both active there is still one mark and the tooltip lists each notice on its own line. The accessibility label names each side that is active.

### OSC 8 hover replaces and restores the live left group

[[crates/scribe-client/src/status_bar.rs#build_model]] is covered by `osc8_hover_replaces_and_restores_the_live_left_group`, proving OSC 8 hover replaces the complete left model and unhover rebuilds it from current live inputs rather than a snapshot.

The same model test pins muted-arrow and primary-URI tones, the full URI in the status label, and changed workspace content after unhover. Narrow budgets from zero through three columns never overflow.

[[crates/scribe-client/src/status_bar.rs#truncate_url]] is covered by narrow/wide and ASCII head/tail fixtures measured with `unicode-width`, including zero-width bars, the three-column head cut, and wide non-ASCII URI glyphs. [[crates/scribe-client/src/main.rs#TerminalView#refresh_osc8_hover]] is covered by a cache test proving one unchanged cell resolves once and a changed published content snapshot re-resolves without pointer motion.

### Connection dot reflects connection state

 paints the connection dot with the connected (ANSI green) colour when attached and the disconnected (ANSI red) colour otherwise.

### Pane feedback stays out of the window status bar

Transient connection and pane errors are log-only: the band renders no warning glyph and no error copy for them, and the accessible status node omits them too. The only ⚠ the bar may show is the env-capture-degraded one.

### Command status glyphs distinguish outcomes

 maps Success to a check, Failure to a cross, and Unknown to a dimmed `?` that is never failure-styled, while an absent status renders no glyph.

### Env warning fires only when degraded

The feature-006 env-capture warning glyph is emitted only for `EnvStatusState::Degraded`; `Active` and absent states render nothing.

### Sparkline maps percentage to bar level

[[crates/scribe-client/src/status_bar.rs#usage_level]] maps 0–100% onto a `0..=1` bar level, clamps overshoot, and reads non-finite input as idle; [[crates/scribe-client/src/status_bar.rs#rate_level]] saturates at 100 MB/s.

### Metrics scale with the band height

[[crates/scribe-client/src/status_bar.rs#StatusBarMetrics#for_height]] reproduces the 36px reference exactly, repeats it unchanged on every band that can hold the chip, and grows it on taller ones.

The test pins the reference sizes (14px text, 16px readouts, a 22px graph box, 110px for the 16-sample CPU graph and 54px for the 8-sample network one), then asserts 24, 28, 30 and 35px bands all return those same sizes with the graph box still fitting under the top border — the regression it guards is a design that only appears at one height — that a 48px band grows past the reference, and that nothing collapses to zero at the 8px floor the Settings stepper allows. It also pins the two control click points the E2E scripts use — `width - 30` and `width - 14` at 8px in `window-chrome-bands.sh`, `width - 32` at the default in `settings-entry.sh` — inside the derived button rects, so a geometry change fails here before it silently misses a control in the container.

### Usage color escalates with load

 keeps the stat's own identity hue below 70%, then switches to ANSI yellow from 70% and ANSI red at or above 90% — the same warn/danger split the AI context bands default to, so "amber means hot" reads identically across the app.

### Network rate formats to four columns

 renders byte rates right-aligned in exactly four columns across the B/K/M and `>1G` ranges.

### CWD shortens home to tilde

 replaces a `$HOME` prefix with `~` and leaves paths outside home untouched.

### Right side stitches enabled segments in order

 emits git branch, session count (singular/plural), tmux, host, and clock segments in order, each gated on its input being present.

### Remote control summary tallies windows per device

 deduplicates controllers by device in first-seen order and pluralises the per-device window count (FR-009b).

### Share presence badge counts the attached machines

The presence badge of a shared window reports how many machines are attached. Everyone types in a shared window, so it names no holder.

### Centered update CTA reflects progress state

 resolves the centred CTA label and clickability from the update-available version and each `UpdateProgressState`, returning nothing when no update is pending.

### Sparklines pad short history to fixed width

[[crates/scribe-client/src/status_bar.rs#push_cpu]] emits one graph span of exactly `CPU_SPARK_WIDTH` bars for a two-sample history, and the full right side renders the CPU, MEM, GPU, and network chips when their config flags are on.

All but the last two bars are idle stubs at level zero in the dim label colour, then the real samples at their levels in the CPU hue at 72% alpha, between a semibold `CPU` label span and a right-aligned percentage readout. MEM emits a gauge at its fraction rather than a one-bar graph, and the four chips are separated by three `SpanKind::ChipBreak` spans.

### Right group fits the band by trimming graphs then dropping sections

[[crates/scribe-client/src/status_bar.rs#fit_right]] is covered by `right_group_fits_by_trimming_graphs_then_dropping_sections`, fitting a full right group (branch, sessions, host, all four stat chips) into shrinking widths under a monospace stand-in shaper.

The full width leaves the group untouched. Three bars short, CPU and GPU each lose bars while the shorter network graphs keep theirs and nothing drops. Thirty-two bars short every graph sits at the four-bar `MIN_SPARK_WIDTH` floor with every section still present; one pixel past that the GPU chip drops while the surviving graphs stay at the floor. A width that only holds the branch keeps exactly the branch, and zero width empties the group. Every fitted group measures within half a pixel of the width it was given.

## Config bounds

Tests that a config read from a file is inside every enforced bound, and that loading does not narrow what the runtime honours as given.

### A loaded config is inside every bound

A file with every bounded value far above its range loads with each at its maximum, and one with each far below loads at its minimum.

The values the runtime acts on as given come through unchanged: a 60 s pulse, a 9000 s timeout, a year-long update interval, ports 80 and 443, a participant limit of 500. The two runtime floors apply: a 1 s update interval loads as 300 s and a negative state timeout as zero. A default config is unchanged by the clamp, and an unset prompt-bar size stays unset.

### A stored profile is clamped when it is applied

Switching to a stored profile applies it through the same bounds a config read from `config.toml` gets, so a hand-edited or older `profiles.toml` cannot put an out-of-range value into the running window.

The store keeps what its file said; the config the switch writes and returns has an oversized font and status bar at their maximums, and a chosen port is left as written.

### An empty table equals the default

Every config struct parsed from an empty table equals its `Default`, and a bare table header in the file changes nothing.

A missing table takes a struct's `Default`; a present table with a key missing takes that key's serde default. The first test parses each of the 29 structs from nothing and compares it, field for field through `Debug`, with `Default::default()`; it then drops each key in turn from the struct's complete table and checks the result is still the default. The second parses a whole config from each table header alone, nested ones included, and compares it with the default config. Together they prove the two sources of a default agree for every field.

## GPUI Settings Window

Unit tests for the GPUI settings window that replaces the deleted `scribe-settings` GTK/wry app, proving the current page model routes controls correctly and that a second launch hands off focus rather than opening a duplicate. See .

### Per-page parity checklist

Every settings page exposes controls, and each config-backed control routes through the apply path with the value the window reads for it.

[[crates/scribe-client/src/settings/apply.rs#apply_config_key]] returns an error for a key no applier routes, so a control whose top-level prefix was never wired fails this check instead of passing it silently and reporting a no-op edit as saved.

Window-placement coverage converts the live terminal bounds into a launcher anchor and proves the settings rectangle is centered over that anchor before display clamping. Updates additionally proves release navigation stops at both ends, HTTP(S) link targets survive parsing, sanitized HTML becomes readable typed note blocks without duplicate version chrome, and the persistent nested scrollbar tracks scroll progress only when notes overflow.

### Sharing choices say what each does

The Remote page names the sharing choices in the words the phone uses and explains the chosen one. A control with nothing to do is inert rather than hidden.

The model test requires the label "When another device connects" with exactly
Take control and Share, a description for every value of both choices
that fits the label column, and no description for an ordinary control. The
window test requires "A phone taking control" live by default and inert with its
reason once devices share, the section heading "Sharing", and the
notification rows still gated through the same table.

### The phone app's download code

The QR code on the Remote page is the release link's symbol module for module, and a settings search finds the section.

The first test paints the runs the way the window does and compares every
module with the encoder's own answer for that column and row, so a dropped,
overlapping, inverted or transposed run fails it. It also requires the link to
be the latest-release redirect for `scribe-mobile.apk`. The second requires
[[crates/scribe-client/src/settings/mobile_app.rs#matches_search]] to accept
the words a person would type for it, since the section is drawn by the window
and no control would otherwise match.

### Retired tab width stays retired

The Appearance control inventory excludes `appearance.tab_width`. Legacy TOML
still parses, and the serializer used by Settings saves omits the retired key.

### Theme preset cache

The settings window caches all 192 presets, gives each menu row background, foreground, and ANSI 0–7 chips, previews active `Custom` colors, keeps `Custom` last, and opens with the selected row visible.

#### Preset preview order

Each named row previews background, foreground, then ANSI normal 0-7 from its
resolved theme.

#### Active Custom preview

The Custom row previews inline `[theme]` colors only while Custom is active, so
a stale inline section cannot masquerade as the selected preset.

#### Selected row visibility

Opening the 193-row menu scrolls its selected final row fully into view.

### Theme preset filtering

The preset menu narrows its cached rows without changing their selection, preview, or apply paths.

#### Display-label matching

Case-insensitive display-label substrings narrow all 193 preset and Custom rows, while an empty filter restores the full list and an unmatched filter yields none.

#### Escape order

Successive Escape presses clear preset-filter text, close its menu, then clear page search so each transient layer unwinds independently.

#### Keyboard routing

Open-menu key routing sends Up/Down, Enter, and Escape to menu actions, consumes Left/Right and Tab, and leaves Space to the native filter input.

#### Modified Tab routing

An open menu consumes both Tab and Shift+Tab so reverse traversal cannot move page focus behind the menu.

#### Filtered highlight

Highlight movement wraps at both ends using the filtered row count and yields no row for an empty result.

### Closed theme preset debounce

Repeated Left/Right steps update the closed preset label immediately but settle through one apply; Escape restores the saved label without applying.

### Color selector palette

The shared selector maps clickable interior palette points to canonical hue-correct colors, while keyboard preset stepping moves both directions through the fixed order.

### Color selector menu geometry

The color menu clears its compact trigger and aligns their right edges, preserving the source row while the wider palette is open.

### Prompt bar color overrides

The Colors page names all five prompt-bar parts and keeps each optional override paired with a keyboard-reachable reset action.

#### Theme defaults follow the live palette

An unset override maps from the window's already-resolved `Theme` cache on every render, including the prompt text's 50% alpha; reload replaces the cache after preset or custom-theme edits.

#### Reset is a keyboard focus stop

Each reset follows its color trigger in traversal and activates the same empty-value commit used by pointer input.

#### Reset omits optional TOML keys

Resetting all five overrides clears their `Option<String>` fields and serializes no prompt-bar color keys, rather than persisting empty strings.

### Keybinding coverage

The keybindings page lists every action the apply path routes under `keybindings.*` (the full 50+ set), and each action's current combos read back through  without panicking, so no shortcut silently disappears.

### Shortcut capture

The keybinding rows record a pressed chord rather than typed text, so the unit
coverage pins the grammar a capture writes, the keystrokes it must refuse, and
the conflict rule.

A wrong answer to any of the three is either an unusable terminal or a shortcut that silently never fires. A captured Ctrl+Shift+T spells `ctrl+shift+t`, in the same vocabulary the client's own dispatcher parses back, and modifier-only presses are recognized as "still waiting" rather than as the shortcut.

#### Unbindable keystrokes are refused

A keystroke with no Ctrl, Alt, or Super is refused, because binding a plain key to a layout action takes it away from the terminal for good.

A key the client's parser has no vocabulary for (an F-key) is refused too: the runtime would never match the combo it wrote.

#### Conflicts are named before they are written

A combo another action already owns is refused with that action named, and re-pressing a row's own combo is not a conflict with itself.

The comparison folds modifier order and the `super`/`cmd` alias first, so a hand-written `super+ctrl+w` and a captured `ctrl+cmd+w` are recognized as one shortcut.

#### Actions read as product language

Every keybinding row is labelled in the same sentence case the other settings pages use, with `Claude` and `Codex` intact and no underscores left, so the page reads as a list of things Scribe does rather than a dump of config field names.

### Scrollbar gestures map back onto the scroller

The content pane counts pixels where the pure geometry counts scrollback rows, so the direction of the mapping back onto the scroller is the one thing the shared module cannot check for it.

A track press at the top resolves to the full display offset and a press at the bottom to zero; [[crates/scribe-client/src/settings/window.rs#content_scroll_offset]] turns those into a rewound scroller and a fully scrolled one respectively, and a downward thumb drag from the top moves the page down rather than up.

### Singleton focus handoff

The first launch becomes the primary; a second launch against the same paths sends a `focus` command with the anchor and returns `AlreadyRunning`.

The primary's own listener thread, the one the standalone window starts, then accepts the connection, verifies the peer UID and delivers that exact focus request. A frame naming an unknown command is dropped, and the server's `{"cmd":"quit"}` frame behind it is delivered as a quit.

A failed `accept` does not end that thread: descriptor exhaustion, an aborted connection and an interrupted call are waited out with a delay that doubles up to two seconds, and only an error that says the descriptor is no longer a listening socket stops it.

### Saved geometry round trips

A geometry record written by the settings window reads back unchanged, with or without a position, and a file the retired app wrote still loads.

The record a close produces from a resized window is whole logical pixels and passes the same fit check the next open applies. A window whose platform hides its origin records the size alone. A legacy file carrying `open = true` and both coordinates parses to the same geometry.

### Writes are observable

The parity checklist re-applies each control's current value, so it cannot see a write that lands in the wrong field or one that succeeds and changes nothing. These tests write a value the key does not already hold and read it back.

#### Every control

For each value-holding control on every page, and each badge color, a different value is written (the other toggle state, another option, a step inside the bounds, `#123456`, new text) and the reader returns it.

Every other control reads as it did before the write. Two couplings are declared: the prompt-bar font size follows the terminal font size while unset, and a theme color edit selects the custom preset.

#### Every keybinding action

Each of the 56 actions is written alone: the combo list it was given reads back and no other action's list moves.

The bare-string form stores one combo, an empty list unbinds, a list past the per-action limit is cut to it, and a non-string value is refused.

#### Keys without a control

Keys the apply path accepts but no row renders still write what they name.

Covered: the update channel, the older spellings of the prompt-bar and AI-state keys, the workspace root and badge commands, the whole-table Smart Selection write and reset, and the preset write that drops an inline theme.

#### Out-of-range writes

One table states where an out-of-range value lands for each key the write path bounds.

#### Refused writes

An unknown key under each prefix, a value of the wrong shape, and a keybinding action the config has no field for are refused and leave the config byte-identical.

An edit refused because `config.toml` does not load is reported with the one-line summary of the error: its first line, with nothing the file quoted and no line breaks.

### The keybindings page lists every action under its section

The keybindings page shows each action under a section heading in a fixed order, and that layout is written out in `the_keybindings_page_keeps_its_sections_and_order`.

Tabs, Panes, Workspaces, Clipboard, Navigation, Application and Terminal editing, each with its actions in the order shown. The same test requires the page to offer exactly the keys `[keybindings]` holds, so an action added to the config and not to the page fails here.

### An edit against the fallback is never written

A settings window that opened while `config.toml` did not load shows the fail-closed settings, and no edit made against that copy reaches the file.

While the file is still broken an edit is refused with one line of the error. Once the file loads, the first edit is still not written: the window adopts the user's table (their own Smart Selection rules, not the fallback's stripped defaults) and asks for the edit again; after that edits proceed. A second test drives `commit` itself and checks the guard answers before the write path does.

### Workspace root focus follows the path across a reload

With Remove `/a` focused, a file that lists `/b` first keeps focus on `/a`; one without `/a` moves focus to the path input; roots added above the input leave focus on the input.

### Search leaves no hidden keyboard target

With focus eleven stops in on Appearance, a search that lands on Workspaces leaves focus on that page's entry, not on the root's Remove at the same position.

Ctrl+K followed by Escape on the Workspaces page does the same for a Remove that was focused, because the focus ring is hidden from then on.

### Focus stays on its control when rows change

With Remove rule focused, a config with one rule fewer leaves focus on Remove rule. When Move up disappears because its rule reached the top, focus stands on that rule's row.

### A refused rule action keeps the selected rule

Move down while the window shows the fallback is refused, and the same rule stays selected.

### An open field follows the file until it is edited

An open Font family field shows the font a reload brings. Once it holds a draft the draft stays, and its Escape value becomes the one on disk.

### Refreshing keeps the release on screen

Refreshing a stale list while its third release is shown stays on that version when a newer release has moved it to the fourth place.

### Closing writes back nothing untouched

On a temporary config in a child process, closing with an inherited prompt-bar size open leaves it unset, and closing with a font size open that another writer changed keeps the newer size.

### Focus follows a moved action

On a temporary config in a child process, Enter on an action's Move down moves it, and Enter again moves the same action on until it reaches the bottom, where its rule's row takes focus.

### Closing the window saves a typed number

Closing with an exact font size still open tries to save it. The window shows the fallback, so the refusal in the status line proves the attempt without writing a config.

### Custom theme seeding

Choosing Custom while on Dracula keeps Dracula's background. Editing the cursor while Dracula is chosen does too, even when an old inline `[theme]` table is still in the file.

### Leaving a page

Tests that build a real settings window on GPUI's headless test platform and drive the page-change and Escape paths. They stay off every path that writes the config or starts a server action.

#### Every way off a page clears the same things

A window littered with one of each transient ends in the same clean state whether the page changes by a contents-list selection or by a search that stops matching it.

The litter is a status line, an open menu with filter, highlight and preview, an open palette, a listening shortcut row and a scroll offset.

#### Escape closes the menu's preview with it

With the preset menu open and a preset previewed under the pointer, Escape closes the menu and drops the preview and the keyboard highlight. Before the fix the preview stayed painted over the page.

### A choice menu closes as a whole

Closing the open choice menu leaves nothing of it: no open key, highlight, filter text, composition or hovered preview.

Successive Escape presses against a menu with filter text unwind one layer each: the filter text and its composition, then the whole menu with its preview and highlight, then the page search behind it, then nothing.

### Text inputs keep their parts together

A settings text input's text, in-flight composition and rejection are one value, so replacing the text cannot leave a composition range or an error that belonged to the old text.

Replacing drops both; a bare text write is the one operation that leaves them alone, used where an open field is re-seeded. Reverting to the opening value and clearing leave nothing of the edit behind.

### Shared numeric ranges

A stepper's range and the range its write path clamps to are one constant, and a step never moves a value against the pressed direction.

#### A stepper and its write path share one range

For every declared stepper, a write beyond either end of the range it shows is stored at that end, or refused when the field's type cannot hold the number, and both ends themselves are writable.

#### A step never moves against its direction

Inside the range a press is a clamped step. From a value above the range, `+` leaves it where it is and `−` steps it down; below the range the mirror image holds.

### Server actions run off the UI thread

The pieces of a settings server action that decide what may start and what a reply means are plain values, tested without a window.

#### One action of a kind at a time

While a trust refresh is in flight, a second refresh, Trust it, Remove and Revoke are each refused and handed the running action's pending line.

The update check and the keystore probe still start, being different kinds, and the manual keystore check is refused while the gated toggle's probe runs. Finishing a kind frees it. Action keys that complete locally claim nothing.

#### A result does not replace a newer message

A finished action writes the status line only while the line is still its own: its pending line, the answer a refused click got on its account, or nothing. A line written since by anything else stays.

A page change keeps the pending line of an action that is still running and clears it like any other once the action has finished. A click refused because one of its kind is running is told to try again, naming what it waits behind. The env-persistence toggle flipped on while a keystore probe is in flight is not refused: it waits for that probe, and the probe's answer reports on the toggle rather than on the manual check.

#### A worker that cannot start is a request that did not complete

When the OS refuses a worker thread, the job is dropped unrun and its result channel closes, which callers already show as "the request did not complete". Nothing panics.

A worker that starts delivers what its work returned, and one whose job is dropped before finishing closes the channel the same way.

#### A failed trust read is no state at all

A trust refresh that loses either the LAN-environment reply or the trusted-network reply produces no state, rather than one that reads "addable and not trusted".

With both replies it is loaded and offers Trust it only while the network is addable and not yet trusted; a never-loaded state offers nothing.

## Terminal Image Release Gate

The release gate assembles `test-output/terminal-images/release-manifest.json`, the machine-readable counterpart of the human Evidence Index, mapping every specification criterion id to its evidence without copying specification prose.

`tests/e2e/terminal-image-release-gate.sh` runs no Scribe runtime of its own.
Every claim it publishes is read back out of evidence a sibling gate already
wrote into the same output directory, so the manifest can only be green when
those gates ran and passed together. It must therefore follow a green
`just e2e` and the terminal-image visual suites rather than replace them.

### Criterion table cannot drift from the spec

The criterion count is re-derived from the spec on every invocation.

A new acceptance criterion fails the gate until its id is mapped to evidence.
Specification text remains solely in `specs/020-terminal-images/spec.md`;
release JSON carries ids, evidence paths, and verdicts only.

`just e2e-release-gate` counts the acceptance bullets and passes the total in.
The script refuses a table whose row count disagrees, which stops a criterion
being silently omitted without maintaining a second prose copy.

### An unproven criterion cannot be green

A missing evidence file, or one that never recorded its marker, marks every
criterion depending on it unproven and fails the run.

Each criterion names the evidence files that prove it, and each file is
certified against a marker literal — a typed status for most gates, or the
load-bearing fact the gate exists to record.

The manifest is still written on failure, because a reviewer needs to see
which criterion is unproven rather than an absent file. Marker literals are
JSON fragments carrying quotes, so they are escaped before embedding; the
failure path must publish a manifest a parser can still read.

### Native evidence is pinned to the candidate

`macos/metal.json` is certified against `candidate_sha` rather than a status,
so a green native run against an older tree can never satisfy the gate. The
native corpus must be re-run against the release candidate itself.
