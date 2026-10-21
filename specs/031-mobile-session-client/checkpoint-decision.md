# Mobile state-transfer decision

Status: selected for implementation, 2026-09-25. Tracking: `scribe-8wnk.10`.

## Evidence

`crates/scribe-server/tests/mobile_checkpoint.rs` uses the production server
Term, `take_session_replay`, `snapshot_term`, compression and decode path. It
compares uninterrupted parsing with reattachment followed by identical bytes.
Plain ANSI survives. Combining marks, current SGR for subsequent text, inactive
primary-screen content, split escape continuation and Kitty keyboard mode do not.
These results reproduce the earlier probe with the real capture function.

The first successful server run was `be1440016`; both capture tests passed.
The enclosing job subsequently failed on lint issues, so its overall status is
not a successful verification gate. The focused tests establish the state-transfer
finding; subsequent checks track build/lint separately.

## Decision

The mobile session profile sends complete authoritative display frames, not an
ANSI checkpoint for a client parser. The existing server Term continues parsing
all output, including output received while no phone is attached. Saved cursors,
SGR, margins, partial control sequences and both grids remain there. After a
screen switch or the completion of a partial sequence, the next frame contains
the correct resulting display. Mobile input modes are captured with that frame.

A frame contains rows of run-length encoded cells, full combining text,
foreground/background/underline colors, explicit style and wide-spacer bits,
cursor state, effective DEC/Kitty input modes, and history viewport position.
A receiver validates dimensions, row widths, cell text/style and mode bounds
before expanding or painting. It replaces the previous complete frame atomically.
No mobile parser replay or reconstruction is required.

This changes the proposed mobile architecture in a useful way: share transport,
validation, control/input encoding and image state, while the existing desktop
parser remains in its current client. Do not extract or maintain a portable copy
of its private parser state just to satisfy an abandoned checkpoint design.
The feasibility prototype remains a diagnostic comparison, not the production
state model.

## Flow and budgets

Start with one foreground pull request at a time, paced server-side to at most
20 requests per second per authenticated connection. No output subscription,
per-PTY mobile queue or unbounded bridge stream exists. Capturing a frame clones
bounded state, releases locks, then writes to the socket. A stalled phone blocks
only its own task, with a response timeout and cancellation on revoke/disable.

The initial viewport cap is 65,536 cells and 128 UTF-8 bytes per cell. History is
requested as a viewport up to 2,000 retained rows behind live output rather than
shipping all history on every frame. Full response frames remain below the 8 MiB
wire cap. A response too large to encode returns a resource refusal. These are
ceilings, not latency or memory measurements.

Run-length encoding reduces repeated spaces and backgrounds without introducing
delta recovery state. Measure normal AI/TUI traffic and dense color output before
release. If complete frames consume excessive bandwidth, add revision-based
changed-row records with a full-frame recovery operation. Do not optimize by
returning to an incomplete client ANSI checkpoint.

## Remaining implementation gates

Text and canonical image scenes need one coherent publication boundary. Merely
taking the Term and image mutexes in order is insufficient when the reader feeds
text before publishing image mutations. The initial observer refuses image-bearing
viewports explicitly; it cannot claim graphics parity until that boundary and
mobile composition are implemented.

Control still needs server-enforced session leases, input encoding against
current modes, desktop notices/reclaim and geometry restoration. A displayed
input-mode record alone grants no authority. Physical-device performance,
large-output behavior and final protocol compatibility fixtures remain required.

The production parser-gap evidence and state-transfer decision close this
specific investigation. They do not close the complete mobile portability or
application-delivery epic.
