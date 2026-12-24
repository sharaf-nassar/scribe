# Mobile client design: Console

Status: implemented in `apps/mobile/lib/` on 2026-12-17. This is the visual
and interaction design `spec.md` left open under "Mobile interaction design".
Where the two disagree, this file is newer.

## Direction

Console is the "terminal instrument" direction the spec recommended. The phone
should feel like the same product as the desktop settings window: one
near-black ground, hairlines instead of cards, and colour used only to report
state. The terminal is always the loudest thing on screen.

Two other directions were mocked up and rejected on 2026-12-17: an
all-monospace one that styled the chrome as a terminal interface (dense, long
labels got tight) and a layered, card-based one with a mint accent (more
colour competing with terminal output).

## Tokens

Defined once in `apps/mobile/lib/theme.dart`. Screens never use a raw colour or
font size.

| Role | Value | Use |
|------|-------|-----|
| ground | `#0c0d0f` | the one surface, including behind the terminal |
| raised | `#17181c` | sheets and the small floating controls only |
| hairline | 6% white | the rule between rows and regions |
| edge | 12% white | outlines of fields, buttons and sheets' controls |
| text | `#edeef1` | primary text and the filled primary button |
| dim | `#9aa0a8` | body text, icons, key labels |
| quiet | `#7d838d` | secondary text and idle state (4.6:1 on ground) |
| live | `#6e8bff` | this phone's control, the cursor, focus, a latched key |
| attention | `#e9b44c` | a session waiting on a person |
| ok | `#5fc48c` | connected, an agent working |
| error | `#ff7a70` | failure and destructive actions |

Type: IBM Plex Sans (400, 500) for the interface and JetBrains Mono for
anything the machine produced: addresses, paths, sizes, fingerprints, key
labels and the terminal. Sizes are 28 display, 16 title, 15 body, 13 caption,
12 tag and data, 11 tracked capitals for section labels. Interface text
follows the system text scale; terminal text and key labels do not, so
accessibility scaling never changes how much of a session fits.

Geometry: 4 dp corner radius, 8 dp on the top of a sheet, a 4/8 dp spacing
rhythm, 20 dp screen gutters, rows at least 64 dp tall and every control at
least 48 dp, except the key row, whose keys are 48 dp tall and share the
screen width like a keyboard's.

Icons are twelve line glyphs drawn on a 24 grid with one 1.6 stroke
(`GlyphIcon`), not the platform's filled icon font.

State is always a dot and a word (`StateMark`), never colour alone. A working
agent's dot breathes unless the system asks for reduced motion.

## Screens

The app is four screens, one below the other: computers, a computer's
windows, one session, and that session's board. The stack follows the
connection: a session that ends or a computer that is left takes its screen
with it, and the system back gesture is the same as the back button.
Screens slide in from the right and out to the left in 260 ms and never
fade, which needs no full-screen offscreen buffer on a high-resolution
display; reduced motion removes the slide. The cost is that the system back
gesture has no animated preview between screens.

### Computers

Saved computers first, each with its name, endpoint, connection method and a
dot that is solid when the local network is advertising it right now. Below
them, computers found on the network that are not saved yet. The search runs
when the screen opens and on pull-to-refresh, which departs from the spec's
"discover is an explicit action": it costs one multicast query and trusts
nothing it finds. Adding by address is a sheet behind the one primary button.
A row's menu renames or forgets the computer. First run explains how to turn
on remote access on the computer.

A released build that finds a newer release says so in one notice above the
list, with Update as its action; the notice becomes the download's progress,
then a line saying Scribe will close to finish. A failure replaces it with
what went wrong and Try again. The foot of the list names the installed
version, and the screen's menu offers Check for updates. Nothing here
interrupts a session: the offer lives only on this screen and waits for a tap.

An unknown computer's fingerprint is shown in a sheet that cannot be
dismissed by accident, in groups of four characters, four groups to a line.
Declining returns to this screen.

### Windows

This screen replaced the flat session list on 2026-12-18, which reversed the
spec's "window layout reconstruction does not appear in the navigation": on a
phone the layout is the quickest way to recognise a session.

Sessions waiting on a person come first as rows under "Needs you", each
opening directly. Below them each window is a short section: a heading with
how many tabs it holds and how many need a person, then its workspaces as
entries, then a picture of the one workspace that is chosen.

An entry carries the workspace's colour and name, its number of tabs and its
most urgent agent state as a dot. Entries wrap onto as many lines as they
need, so every workspace of a window is visible and one tap away however
many there are. The chosen entry is outlined in the workspace's colour; a
window starts on its first workspace.

The picture is the chosen workspace as the desktop draws it, in the
desktop's own two chrome tones and as wide as the phone: a bar of its tabs
over the pane cards of the tab that is showing. Tabs share the bar between
104 and 200 dp each, and a bar with more than fit scrolls sideways. The
showing tab is a card in the pane's fill with rounded top corners, outlined
on its top and sides and running into the pane below, with a tick in the
workspace's colour along its top; resting tabs sit flat with a dim title and
a mark between them. A tab shows its most urgent agent state as a dot.

A pane's screen is drawn from the session's real cells, as characters where
a cell is at least 2.2 dp wide, which a full-width workspace usually allows,
and otherwise as one bar per run of text in that run's colour. A waiting
pane is ringed in the attention colour. Panes that share a tab each carry
their session's title; a lone pane is already named by its tab.

A tab switches which tab its workspace shows and a pane opens its session.
Choosing a workspace or a tab changes what the phone shows and nothing on
the computer, which keeps looking separate from controlling. The choices
last while the computer stays connected.

Two earlier shapes were tried and dropped the same day. Drawing every
workspace of a window at once, as the desktop does, left no room to read or
touch anything in a real window of nine workspaces; drawing it wider and
scrolling sideways hid most of it. A separate screen for one window became
unnecessary once a workspace had the full width.

Typing in the search field swaps the windows for a flat list of matching
sessions grouped by workspace. A computer too old to describe its windows
gets that list and a line saying an update would show them.

Pictures refresh every two seconds and only for the panes on screen, one tab
of one workspace per window; they stop while a session is open.

### Terminal

A two-line header (title; computer, size and state), the terminal edge to
edge, and one region at the bottom that changes with the phone's role:

- Watching: a bar that says so and offers "Take control". It also carries a
  pending request, another controller's name, a refusal, and a lost
  connection with "Reconnect".
- In control: the key row, above the keyboard when it is open.
- Sharing, on a computer set to share: the key row from the moment the
  session opens, with "Shared" in the header where "You control" would be.
  There is no bar and nothing to take or release, and the session menu does
  not offer to resize the session, which stays the computer's size.

Touch on the terminal is always local and never resizes the session:

| Gesture | Effect |
|---------|--------|
| drag up or down | scroll, first within a screen taller than the view, then into history, a row at a time with momentum |
| drag sideways | pan a screen wider than the view; a thin bar shows the position |
| pinch | text size in half-point steps, after a dead zone that ignores a clumsy two-finger touch |
| tap | raise the keyboard (in control or sharing) |
| long press | open the screen's text for selection and copying |

On a screen too short for everything, such as a phone on its side with the
keyboard up, the header gives way and only the terminal and the key row
remain. The first screen's title and the session search scroll with their
lists for the same reason.

A drag locks to its dominant direction. Scrolled back, a "Live" control
returns to the newest output, and so does typing. A lost connection dims the
last frame instead of leaving it looking live. The header's fit control
shrinks text until every column shows, and restores the previous size on a
second tap.

### Project bar

Added 2026-12-20. A session inside a project has one more line, between its
header and the terminal, for what the desktop shows around the same
terminal: the CI run bar and the Beads board. It is one 44 dp row in two
halves, each a button. A project with neither takes no room.

The runs half is a state as a dot and a word ("CI running"), the branch, and
"+1" when more pushes are showing. One push speaks for the bar: one still
going, else one that failed, else the newest. Running breathes in the live
colour, which already means work in flight; passed is ok, failed is error,
cancelled is quiet, queued is a quiet ring, and a push the computer could
not refresh reads "Stale" in the attention colour. The board half is the
word "Beads" and what is open on the board: in progress, ready and blocked
when it has the line to itself, only the first of those when it shares it.

The halves share the line while each has room and go one above the other on
a narrow phone or at large text. The bar stays when the keyboard is up. It
gives way with the header on a screen too short for both.

A finished push does not stay on the bar. The computer shows one that passed
for ten minutes and one that failed for a day, on its windows and here
alike, so a phone, which cannot dismiss a run, is not left showing last
week's.

The runs half opens a sheet: each push as a line of branch and commit with
its state, then its workflows as rows with how long each has run or took.
Tapping a workflow copies the link to its run. The phone opens nothing
itself.

### Board

Added 2026-12-20. The board half opens a screen of its own, since a board of
hundreds of issues is not a sheet. The desktop's five lanes side by side do
not fit a phone, and a sideways-scrolling board hides most of itself, which
is why a window stopped being drawn that way two days earlier. So the lanes
are entries with their counts, wrapping as a window's workspaces do, the
chosen one outlined, and its issues are rows beneath: a title on up to two
lines, then id, priority and age in mono, and "2 blockers" in the attention
colour where something holds it up. The board opens on In progress, else
Ready, else whatever holds anything.

An issue opens to a sheet with its full title, lane, epic and the issues it
waits on, and a button that copies its id. Everything on it comes from the
board the phone already holds.

The board is read-only by decision, not by omission. Spec 024 gives issue
detail and writes to the local owner of a window only, and a phone is a
remote viewer; changing that is a trust decision for that spec, not a
layout question for this one. A person who wants to act on an issue has the
session one tap back.

## Input

Taking control raises the keyboard and typing goes straight to the session;
there is no draft field. The keyboard is opened as a password-style field,
the one type keyboards neither predict, correct nor learn from. It edits a
hidden padded buffer and only the difference is forwarded: characters as
text, deletions as Backspace, Enter as Enter, and a move of the keyboard's
own cursor as arrow keys. Text a keyboard is still composing is shown above
the key row and sent when committed.

Key row: `esc tab ctrl alt ← ↓ ↑ →`, more, keyboard. Keys that type fire on
touch-down with a haptic tick and arrows repeat while held; the two that open
or close something act when the finger lifts, because a new sheet cancels a
touch that is still down. A modifier tap arms it for the next key, a second
tap locks it (shown by a bar under the label) and a third clears it. "More"
opens a sheet half the screen high and undimmed, so the terminal stays
visible while its keys are tapped: Ctrl chords, navigation keys, F1 to F12
and shell symbols, under Compose and Paste. Copying, resizing and releasing
control live in the header's menu.

Compose is a multi-line field with autocorrect and dictation for prompts to
agents. Nothing leaves the phone until Insert (as typed) or Send (with Enter).
Text with line breaks is sent as a paste.

Paste still previews the clipboard and warns about line breaks before sending.
An iPhone sends one line without the preview, since iOS has already asked.

Resizing the session to the phone stays an explicit menu action that states
the size it will use and that the computer's size returns on release.

## Not in this design

Push notifications, images inside previews, switching the computer's own
active tab from the phone, in-terminal text selection handles, user-defined key rows and gesture remapping, a two-pane
tablet layout, and iOS. Of the project bar and board: issue detail and
editing, the Flow view of an epic, a run's jobs and steps, dismissing a run,
opening a run's page from the app, and showing either on the windows screen
before a session is open.
