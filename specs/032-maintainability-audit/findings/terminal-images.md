# Audit findings: terminal-images

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

Server: `terminal_image_state.rs` (3,870 lines) is four modules in one file: (1) grid observer, lines 66-826, a delegating vte `Handler` mirroring Alacritty scroll/erase effects; (2) `TerminalImageProcessPolicy`, 1002-1301, one `v1()` singleton plus nine `*_for_validation` constructors; (3) `SessionTerminal`, 1419-2782, which owns the `GraphicsFramer`, generation/sequence cursors, `CanonicalImageState`, the pending Kitty transfer, the retained RGBA map and five legacy storage slots; (4) `PtyTerminalImageState`, 3120-3365, a ~30-method pass-through adding a watch flag and a revision counter, followed by the feed/ingress orchestration, 3378-3790.

`terminal_image_mutations.rs` owns canonical definitions and placements (clone, apply, swap). `terminal_image_publication.rs` turns a `MutationLog` into live bursts. `terminal_image_replay.rs` plans the whole-scene burst, reused by `terminal_image_handoff.rs`. `terminal_image_sharing.rs` owns the capability latch, master switch and PTY reply planning.

`scribe-pty/graphics_framing.rs` is a per-byte APC/DCS state machine with transactional rollback and handoff export. `scribe-image-decode` holds the paired session/process ledger (`DecodeStorage`, leases, process-wide `transaction_gate`), `DecodeBudget` and the FIFO `DecodeScheduler`. `scribe-common/kitty_decode.rs` does base64, zlib and PNG normalisation.

State ownership: one `tokio::Mutex<PtyTerminalImageState>` per session, held by the PTY reader across framing, inline decode, Term feed and publication. One process-wide `StorageProcess` (ledger mutex plus gate) is shared by every session through the `v1()` policy.

Client: `terminal_image_scene.rs` is a three-line re-export of remote-core `image_scene`; `gpui_image_lifecycle.rs` is the per-window `RenderImage` cache; `terminal_image_renderer_probe.rs` is a flag-gated fixture window.

## img-decode-gate-1: Image decode runs inline on the PTY reader under a process-wide std mutex that every session's every read takes

- **Lane:** stability (concurrency-lifecycle (blocking on async workers, cross-session head-of-line blocking))
- **Reviewer verdict:** Confirmed; value 4/5; effort L; regression risk medium
- **Auditor scores:** Severity 4/5, Likelihood 3/5, confidence 4/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/terminal_image_state.rs:1540-1566 (SessionTerminal::process_bytes, lock_transaction at 1545)`
- `crates/scribe-server/src/terminal_image_state.rs:2118-2136 (in_storage_transaction)`
- `crates/scribe-server/src/terminal_image_state.rs:2364-2440, 2612-2668 (stage_kitty_event / stage_sixel_event: admit + decode inside the gate)`
- `crates/scribe-server/src/terminal_image_state.rs:3006-3016 (decode_limits: 2,000 ms deadline)`
- `crates/scribe-server/src/terminal_image_state.rs:3753-3790 (async process_pty_reader_ingress calls process_bytes synchronously at 3776)`
- `crates/scribe-server/src/ipc_server.rs:12862-12931 (process_pty_chunk: session image mutex held across the call)`
- `crates/scribe-image-decode/src/lib.rs:131-144, 433-446 (StorageProcess::transaction_gate, rollback, lock_transaction)`
- `crates/scribe-image-decode/src/scheduler.rs:278-325 (admit: Condvar wait up to queue_wait)`
- `crates/scribe-pty/src/graphics_framing.rs:1990-2031 (EventOutput: 32-byte inline Raw events)`
- `specs/020-terminal-images/contract.md:147`
- `specs/020-terminal-images/plan.md:20`

**Evidence**

All production sessions use `TerminalImageProcessPolicy::v1()` (ipc_server.rs:9398, attach_flow.rs:471), so they share one `StorageProcess` and one `transaction_gate`. `process_bytes` takes that `std::sync::Mutex` unconditionally, for text-only reads too, and holds it through framing and the inline Kitty base64/zlib/PNG or Sixel decode, whose deadline is 2,000 ms. The caller is an async fn on a tokio multi-thread worker (main.rs:126); there is no `spawn_blocking` or `block_in_place` on this path.

The frozen contract row for `max_concurrent_decodes` says "process worker permits ... Prevents CPU/memory fan-out without serializing all panes", and plan.md:20 says "text-only streams never enter the decoder path. Decode runs on a bounded worker pool". The implementation serialises all panes.

Because of the gate, at most one permit is live at a time. The scheduler's concurrency of 2, queue depth 8, 1,000 ms queue wait, `QueueFull`/`DeadlineExpired` and in-flight cancellation are therefore unreachable in production: `cancel_session` is only called from the session's own reader (state.rs:1791), and `cancel_target` only from scribe-test.

The gate exists only so process-scope peak counters can be rolled back exactly. No production code reads `requested_peak`, `observed_peak`, `storage_counters` or `storage_ownership`; the only readers are in scribe-test.

Text reads hold the gate longer than they need to. The framer copies every ground byte into 32-byte inline `GraphicsEvent::Raw` events and then `SessionTerminalOutput::Raw`, and all three production consumers discard `Raw` (state.rs:1978, 3390; terminal_image_sharing.rs:237). Each read also makes roughly a dozen process-ledger lock acquisitions.

The project has already fixed this bug class elsewhere: beads scribe-i79.28 moved `Pty::drop` to `spawn_blocking` "off every worker", and d73ccd7 moved snapshot+zstd encode to `spawn_blocking`.

**Why it matters**

Pane A receives a large Kitty PNG or Sixel. Its reader decodes on a tokio worker while holding the process gate, for tens of ms up to 2 s. Every other pane with PTY output during that window calls `process_bytes` and blocks its own worker thread on the std mutex. With as many active panes as workers, the runtime stops servicing IPC, key input and attach until the decode ends. A pane streaming images (timg, mpv --vo=kitty, a yazi preview scroll) repeats this continuously. The same reader also holds the session's tokio image mutex for the duration, so resize, viewport capture and attach replay for that session wait too.

**What the auditor ruled out**

lat.md/terminal-images.md "Exact Requested Storage Accounting" documents that "Session transactions serialize every process peak-increasing reservation", so the gate is deliberate; it does not say decode runs inside it. "Mandatory Decode Scheduling" still claims two concurrent decodes. performance-review.md records 74 ms for a first image and has no multi-pane contention measurement. I grepped `.beads` for `transaction_gate`, `spawn_blocking` plus image, and decode-on-reader: not tracked. I confirmed there is no second policy or process gate in production. I did not run anything; the 2 s figure is the configured ceiling, not a measurement.

**Proposed change**

1. S, behaviour-preserving: add `fn run_blocking_decode<R>(f: impl FnOnce() -> R) -> R` in terminal_image_state.rs that uses `tokio::task::block_in_place` when the current handle is a multi-thread runtime and calls `f` directly otherwise (sync scribe-test probes). Wrap admission through decode in `stage_kitty_event` and `stage_sixel_event`, and the `scheduler.admit` wait.
2. M: delete `StorageProcess::transaction_gate` and `lock_transaction` (three call sites) and make `DecodeStorage::rollback` restore session-ledger peaks only. Process peaks become monotonic high-water marks, as attempt counters already are. `DecodeScheduler` then becomes the real limiter the contract describes. Update the lat accounting paragraph and the paused-rejection probe.
3. Optional: stop materialising `Raw` payloads in `EventOutput`; emit ranges only and let probes slice their own input.

**Pinned by**

Existing: tests/e2e/terminal-image-scheduler.sh, terminal-image-accounting.sh, terminal-image-server-state.sh (two sessions on one process ledger), terminal-image-framing.sh. New characterization test: two `SessionTerminal`s on the v1 policy; while one decodes a max-size PNG on another thread, assert the other's `process_bytes(b"x")` returns within a few ms. It blocks for the whole decode today.

**Enables / depends on**

Makes the scheduler ceilings meaningful and removes the only reason for the Barrier pause hook in `DecodeStorage` (img-validation-ctors-7).

**Reviewer: what was re-checked**

Re-read every cited site and the claims hold.

- **One gate for all sessions:** `TerminalImageProcessPolicy::v1()` is a `OnceLock` singleton (terminal_image_state.rs:1038-1055), and the only production constructors are ipc_server.rs:9398 and attach_flow.rs:471. Every session therefore shares one `StorageProcess.transaction_gate` (scribe-image-decode/src/lib.rs:131-143).
- **Taken on every read:** `process_bytes` takes the gate unconditionally at terminal_image_state.rs:1545-1546 and holds it through framing and staging. `retire_transfers` (1774) and `in_storage_transaction` (2123) take it too.
- **Decode is inline under it:** `stage_kitty_event` (2364-2440) and `finish_kitty_transfer` (2458-2464) admit and decode in place; `stage_sixel_event` does the same at 2629-2640. The deadline is `max_decode_ms` = 2,000 (3013; remote-core terminal_images.rs:64).
- **On a tokio worker:** the caller chain is `tokio::spawn(pty_reader_task)` (ipc_server.rs:9498) -> `process_pty_chunk` (12862) -> `process_pty_reader_ingress`, which calls `process_bytes` synchronously (terminal_image_state.rs:3776). The runtime is multi-thread (main.rs:126). There is no `spawn_blocking` or `block_in_place` in any image file.
- **Scheduler ceilings unreachable:** issue and admit happen on the same thread under the gate and the permit is a local, so at most one waiter and one active entry exist process-wide. `cancel_session` is called only at 1791, itself under the gate; `cancel_target` is called only from scribe-test.
- **Peaks are test telemetry:** no non-test reader of `requested_peak`, `observed_peak`, `storage_counters` or `storage_ownership` exists outside the accessor definitions.
- **Raw copies unused:** the framer copies ground bytes into 32-byte inline Raw events (graphics_framing.rs:1990-2031), and all three production consumers discard Raw (terminal_image_state.rs:1978, 3390; terminal_image_sharing.rs:237).
- **Documented intent contradicts the code:** contract.md:147 says the decode limit works "without serializing all panes", and plan.md:20 says "Decode runs on a bounded worker pool" and "text-only streams never enter the decoder path". lat.md/terminal-images.md:449 documents the gate only as serialising peak-increasing reservations.
- **Tracking:** nothing in `.beads/interactions.jsonl` for `transaction_gate` or `block_in_place`, and nothing in specs 017, 021 or 022. performance-review.md has only single-pane numbers (74 ms first image).

**Reviewer: corrections**

- Commit `d73ccd7` does not resolve in this repo. The same bug class is evidenced by 9a5d267e and c9a0bc7b instead.
- The gate is not there only for unread counters. Process-peak rollback is a spec-021 evidence requirement (specs/021 plan.md:68, 105), and terminal_image_accounting.rs references the peak counters about 104 times.
- Severity is better stated as: other panes' output stalls for the length of each decode, typically tens of ms and at most 2 s on a hostile stream. A full runtime stall needs as many simultaneously blocked panes as workers. I would put likelihood at 2-3, not a firm 3.

**Reviewer: assessment of the proposal**

**Step 1 does not fix the stated mechanism.** It wraps only admission through decode in `block_in_place`. The other panes block on `lock_transaction()`, a `std::sync::Mutex`, outside that wrapper, so each still pins its worker.

**A smaller change keeps the ledger semantics exactly:**
- acquire the gate with `try_lock`, and on contention fall back to `block_in_place(|| lock())`;
- wrap the decode itself in `block_in_place`;
- guard both on `Handle::try_current()` reporting a multi-thread flavor, because scribe-test and `#[tokio::test]` callers run sync or current-thread.

That stops runtime starvation without touching the accounting probes. Panes stay serialised behind a decode.

**Step 2 is the real fix and is larger than M.** Removing the gate changes the documented rollback rule (lat 449-455), the paused-rejection probe, and every process-peak assertion in the roughly 4,000-line accounting probe. It needs an owner decision that process peaks may become monotonic.

**Step 3 is an independent hot-path win** (a 64 KiB text read currently pushes about 2,000 ledger-charged events) but touches framing probes.

None of this is covered by `cargo test`. The image suite is Docker-only scribe-test probes.

## img-orphan-definitions-2: Definitions with server-assigned ids are never freed when their last placement goes, so the session byte ledger fills and later images are rejected with no reply

- **Lane:** stability (resource lifecycle / invariant not enforced (contract says evict oldest unplaced))
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk medium
- **Auditor scores:** Severity 3/5, Likelihood 3/5, confidence 4/5; effort S; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/terminal_image_mutations.rs:464-479 (remove_placement)`
- `crates/scribe-server/src/terminal_image_mutations.rs:316-359 (apply_sixel: new assigned id per image)`
- `crates/scribe-server/src/terminal_image_mutations.rs:270-273 (unnamed Kitty gets next_assigned_image_id)`
- `crates/scribe-server/src/terminal_image_mutations.rs:521-594 (erase_cells, scroll, retain_on_screen)`
- `crates/scribe-server/src/terminal_image_mutations.rs:596-629 (evict_definitions_for_one_more: count only; oldest_definition ignores placement)`
- `crates/scribe-server/src/terminal_image_state.rs:2689-2700 (retain_committed_rgba keeps pixels for every live definition)`
- `crates/scribe-server/src/terminal_image_state.rs:2479-2481, 2538-2539, 2651-2653 (decode Storage error becomes whole-read rejection)`
- `crates/scribe-image-decode/src/lib.rs:519-540 (requested_charge limit check)`
- `crates/scribe-server/src/terminal_image_replay.rs:83-109 (replay and handoff carry every definition)`
- `crates/scribe-remote-core/src/terminal_images.rs:53-57 (128 images, 134,217,728 session bytes, 536,870,912 process bytes)`
- `specs/020-terminal-images/plan.md:108`
- `specs/020-terminal-images/contract.md:120`

**Evidence**

Every Sixel, and every Kitty transmit without `i=`, gets an id above the u32 range that the application can never name. When its placement scrolls out of the margin, is erased, or is cleared by ED2, only the placement is removed. The definition and its RGBA stay in `canonical_rgba`, charged to the session and process ledgers.

Definitions are removed only by a hard delete that selects a placement still present, by RIS, or by count eviction at 128 definitions. Nothing evicts on bytes. plan.md:108 specified "deterministic oldest-unplaced eviction order" and contract.md:120 says `evicted` means "deterministic oldest unplaced definition first"; `oldest_definition()` takes the minimum tick regardless of placement, and only when the count hits 128.

When the 128 MiB session ledger is exhausted, the decoder's allocation fails with `SessionLimit`. That surfaces as `SessionTerminalError::Storage`, which rolls back the whole read: no failure boundary, no PTY reply, no client diagnostic, only a server `warn!`.

**Why it matters**

A long-lived shell pane shows images with chafa, lsix, gnuplot or icat. Each 1920x1080 image is 8.3 MiB of RGBA, so after about 16 images have scrolled away the session holds roughly 128 MiB of unreachable pixels, well before the 128-count eviction. Every later image in that pane is then dropped with no reply (an application waiting on `q=0` times out) until RIS, the master switch, or session close.

Four such panes exhaust the 512 MiB process ledger, after which no pane can show even its first image (`ProcessLimit`). The orphans are also replayed to every attaching viewer and exported at handoff, where they consume the shared 128 MiB handoff ceiling and can push another session's visible scene to the documented "exported empty" downgrade.

**What the auditor ruled out**

I read every site that removes from `definitions` (apply_delete, reset, evict_definitions_for_one_more); none runs on placement removal or byte pressure. lat "V1 Protocol Contract" says "Unrelated unplaced definitions ... survive every other hard scope"; that is Kitty semantics for application-named images, which can be re-placed, and does not cover ids the application cannot name. lat "Exact Requested Storage Accounting" documents that session/process rejection stays a `Storage` outcome, so the silent whole-read rejection is deliberate; the missing piece is anything that relieves the pressure. scribe-test asserts the `SessionLimit` to `Storage` mapping (terminal_image_accounting.rs:664 and others) but has no long-session scenario. Grepped `.beads` for orphan/unplaced: not tracked. Not executed; this is reasoned from code.

**Proposed change**

In `CanonicalImageState::remove_placement`, after removing the key: if the image id is server-assigned (`id.0 > u64::from(u32::MAX)`, the invariant set at mutations.rs:159-161) and no remaining placement on either screen references it, remove the definition and push `FreeImage { evicted: false }`. `retain_committed_rgba` then drops the pixels in the same commit, and clients receive the existing image-scope delete record, so there is no wire change. Skip defining an unnamed transmit-only (`a=t` without `i=`) image at all.

Follow-up for the owners to decide: byte-pressure eviction of the oldest unplaced named definitions before failing a decode. This is where contract.md:120 and the lat statement that storage rejections never enter the protocol taxonomy pull in different directions.

**Pinned by**

Existing: tests/e2e/terminal-image-mutations.sh, terminal-image-convergence.sh, terminal-image-observer-parity.sh (server/client digest equality after scroll and erase). New test in terminal_image_mutations.rs: a Sixel placed then scrolled out leaves `definition_count() == 0` and logs RemovePlacement then FreeImage; a named Kitty image scrolled out keeps its definition.

**Enables / depends on**

Shrinks replay and handoff bursts to what is displayable; makes the 128 MiB handoff ceiling apply to visible scenes.

**Reviewer: what was re-checked**

Re-read terminal_image_mutations.rs end to end.

- **Placement removal never frees a definition:** `remove_placement` (464-479) only removes the placement and logs `RemovePlacement`.
- **Unnameable ids:** `apply_sixel` assigns a fresh `next_assigned_image_id` per image (322, 357), and an unnamed Kitty transmit does the same (270-273, 296). Those ids start above `u32::MAX` (161), so no `i=` can name them.
- **Only three places remove definitions:** `apply_delete` (457, only for placements it removed or an explicit image id), `reset` (508), and count eviction at 128 (597-611). `oldest_definition` (624-629) ignores placement. Grep finds no other `definitions.remove` or `clear`, and nothing reacts to `SessionLimit`.
- **Scroll-out really removes the placement:** `apply_scroll` returns false once the clip is empty (remote-core terminal_images.rs:619-644), so there is no scrollback retention keeping these images reachable.
- **Pixels stay charged:** `retain_committed_rgba` keeps RGBA for every live definition (terminal_image_state.rs:2698-2699).
- **Exhaustion is silent:** a decoder `SessionLimit` becomes `SessionTerminalError::Storage` (2479-2481, 2651-2653, 3040-3041). `process_pty_chunk` only warns (ipc_server.rs:12915-12922) and plans no reply because `image_result` is `Err` (12927-12929).
- **Contract mismatch:** contract.md:120 and plan.md:108 say oldest *unplaced* first. lat.md:588 documents "oldest committed entry".
- **Tracking:** not in `.beads`, spec 017 or spec 022.

**Possible aggravation, not fully traced:** on that `Storage` error `process_bytes` rolls the framer back to its pre-read state (1560, 1581) and production never re-feeds the read. A Sixel that spanned several reads probably leaves the framer mid-DCS, absorbing later output into the body until a terminator or the 16 MiB bound.

**Reviewer: corrections**

- 1920x1080 RGBA is 8,294,400 bytes, which is 7.9 MiB (8.3 MB). The "about 16 images" conclusion still holds.
- lat line 588 documents the current eviction behaviour, so the divergence is contract-versus-lat as well as contract-versus-code.
- The Kitty `I=` image number is explicitly outside v1 (contract.md:37), so server-assigned ids are unreachable by any supported command. That strengthens the finding.

**Reviewer: assessment of the proposal**

The direction is sound, but putting it inside `remove_placement` as written has three problems.

1. **Duplicate free record.** `evict_definitions_for_one_more` (602-608) calls `remove_placement` and then unconditionally removes the definition and pushes `FreeImage { evicted: true }`. With the proposal an assigned-id image would log `FreeImage` twice. `apply_delete` is safe (guarded at 457) and `reset` is safe (ids collected after the loop).
2. **Wrong flag on placement eviction.** Removal through `evict_placements_for_one_more` would log `evicted: false`.
3. **Tension with the frozen contract for unnamed Kitty images.** contract.md:40 says lowercase deletes are "soft" and that "unrelated unplaced definitions survive". Freeing an unnamed Kitty definition on a soft delete, or declining to define an unnamed `a=t`, needs a contract note.

**Smaller, contract-clean first step:** free only when the removed placement is Sixel. Contract chronology item 5 already says erase, scroll and resize "affect Sixel raster". This covers the main workload (chafa, lsix, gnuplot). Do it as a post-pass in the grid-effect callers, or guard on the definition still existing.

The new `FreeImage` entries change mutation logs asserted by the scribe-test mutation, convergence and observer-parity probes. Those are Docker-only; there is no `cargo test` coverage of this file.

## img-kill-switch-decode-3: The master switch and latch gate replies and publication but not decode or retention

- **Lane:** stability (invariant in a comment, not in code (safety lever))
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 2/5, confidence 5/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/terminal_image_sharing.rs:88-92 (images_enabled doc: "Whether image parsing, replies, and retention are active")`
- `crates/scribe-server/src/ipc_server.rs:12887-12924 (process_pty_chunk: unconditional process_pty_reader_ingress)`
- `crates/scribe-server/src/ipc_server.rs:12961-12973 (publish_image_commit: enabled checked only after framing and decode)`
- `crates/scribe-server/src/ipc_server.rs:12821-12840 (release_images_if_disabled: runs only on the reload wake)`
- `crates/scribe-server/src/terminal_image_state.rs:2364-2440, 2612-2668 (stage_kitty_event / stage_sixel_event: no policy check)`
- `crates/scribe-server/src/terminal_image_state.rs:1670-1675 (slots and read_decoded assigned on every commit)`
- `crates/scribe-server/src/terminal_image_state.rs:3084-3088 (PolicyDisabled appears only as a mapping input)`
- `lat.md/terminal-images.md:818-874`

**Evidence**

`SessionTerminal` has no notion of enabled. `process_bytes` frames and fully decodes every Kitty transfer and Sixel string (up to 2 s of work, up to 64 MiB RGBA) whatever `SessionImageSharing::images_enabled()` says. The enabled flag is consulted only afterwards, to suppress replies and skip `commit_and_publish`.

On a disabled or unlatched session the decoded buffer therefore lands in the `kitty_decoded_storage` / `sixel_decoded_storage` slots and `read_decoded`, and stays charged to the session and process ledgers. `release_for_policy_disable` runs once per `ConfigReloaded` wake, so anything decoded after that is not released until the next reload or session close.

`TerminalImageRejectionReason::PolicyDisabled` is never produced anywhere in the server.

**Why it matters**

lat "Image Master Switch" calls `terminal.images.enabled = false` "the first response to a decoder, stream, or GPU incident". After the switch is off, a hostile or buggy stream still reaches flate2, the vendored PNG fork and the vendored Sixel fork on the PTY reader, still takes the process gate (img-decode-gate-1), and still pins up to about 144 MiB per session (two 64 MiB decode slots plus a 16 MiB Sixel body copy). The lever removes advertising but not the attack surface or the CPU and memory cost it is documented to remove.

**What the auditor ruled out**

lat "Capability Lifecycle" says disabling "cancels queued/active work, clears partial and committed state"; that is the transition, and it is implemented. The steady state after the transition is not addressed there, and the doc comment on `images_enabled` claims parsing and retention are gated. contract.md:112 gives `policy_disabled` the meaning "no discovery reply ... cancel and clear at ordered boundary", which is consistent with not decoding. I checked every reader of `images_master_enabled` / `images_enabled` (14 sites): none is upstream of `process_bytes`. A latched session with zero viewers is documented to keep parsing and retaining; this finding concerns only disabled and unlatched sessions.

**Proposed change**

Give the seam the bit. Add `PtyTerminalImageState::process_bytes_with_policy(bytes, decode_enabled: bool)`, or a `set_decode_enabled` written under the image lock by `apply_image_master_switch` and on latch. In `SessionTerminal::stage_kitty_event` and `stage_sixel_event`, when disabled, skip `prepare_kitty_transfer`, `admit_decode` and the decoders and append a payload-free `TerminalImageBoundary::Failure` (category `UnsupportedProtocol`; the reply is already suppressed by `plan_pty_replies(.., false)`). The framer still runs so framing state and cuts stay exact. Fix the `images_enabled` doc if any part stays ungated.

**Pinned by**

Existing: tests/e2e/terminal-image-settings.sh, terminal-image-replies-sharing.sh, terminal-images-functional.sh (kill-switch pass). New test: with the session disabled, feed a complete Kitty `a=T` PNG; assert `holds_image_resources() == false`, the session `requested_current` is unchanged, and scheduler `metrics().issued` did not move.

**Reviewer: what was re-checked**

- **Ingress is unconditional:** `process_pty_chunk` calls `process_pty_reader_ingress` with no policy check (ipc_server.rs:12893-12924).
- **The flag is read only afterwards:** `publish_image_commit` reads `images_enabled()` at 12966-12969 and returns before `commit_and_publish` when it is false (12971-12973).
- **No reader is upstream of decode:** the non-test readers of `images_master_enabled()` and `.images_enabled()` are ipc_server.rs:4858, 9266, 12822, 12968, 13024, 13060, 13760, 15240 and session_manager.rs:603.
- **`SessionTerminal` has no enabled bit:** `stage_kitty_event` and `stage_sixel_event` (terminal_image_state.rs:2364, 2612) always admit and decode.
- **The work is wasted and retained:** canonical state is never mutated on a disabled or unlatched session, yet `commit_events` still stores the buffers in the slots and `read_decoded` (1670-1675). They stay charged until the next decode, the next reload wake or close.
- **Release is reload-only:** `release_images_if_disabled` runs only from the `RefreshPolicy` arm (12797-12803).
- **`PolicyDisabled` is never produced:** its only server occurrence is as a match input at 3086.
- **Documented intent says parsing is gated:** the `images_enabled` doc comment reads "Whether image parsing, replies, and retention are active right now" (terminal_image_sharing.rs:88). Frozen contract.md:86-89 says a session begins text-only and "Once latched, the server parses, replies, and retains". lat 858-860 calls the switch "the first response to a decoder, stream, or GPU incident".
- **Tracking:** beads scribe-aq1.16 (closed) delivered the release-on-transition behaviour only.

**Reviewer: corrections**

- Retention on a disabled session is capped by the 128 MiB session ledger, not about 144 MiB. The three slots would sum to 144 MiB, but the ledger refuses first.
- There are 9 non-test call sites of the flag, not 14. The conclusion that none precedes `process_bytes` is unchanged.
- The same gap applies to any never-latched session, such as one with no capable viewer, not only after an explicit disable.

**Reviewer: assessment of the proposal**

Workable.

**Prefer the parameter form over a setter.** Read `images_enabled()` once in `process_pty_chunk`, before ingress, and pass that one snapshot to both `process_bytes` and `publish_image_commit`. Today the flag is read after decode. A setter written by `apply_image_master_switch` from another task would add a second writer to state that lat says the reader owns.

The framer must keep running so cuts and offsets stay exact, as the auditor says.

**Edge to pin:** a Kitty multi-chunk transfer that starts while disabled and finishes after a latch. Its tail chunks should fail as a malformed transfer, not define an image.

**Ripple:** `process_pty_reader_ingress` is generic and called from scribe-test, so the signature change reaches the probes.

The synthetic Failure boundary's category is unobservable, because replies and publication are already suppressed when disabled.

Verification is Docker-only (terminal-image-settings.sh and others); `cargo test` cannot validate this.

## img-reply-before-mutation-4: Kitty PTY replies are planned before the mutation phase and through a lossy 19-to-8-to-3 category funnel

- **Lane:** stability (duplicated source of truth / error design)
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk medium
- **Auditor scores:** Severity 3/5, Likelihood 3/5, confidence 5/5; effort M; risk medium; behaviour-preserving: no

**Locations**

- `crates/scribe-server/src/ipc_server.rs:12966-12989 (publish_image_commit: plan_pty_replies at 12970, commit_and_publish at 12979, replies returned on its Err)`
- `crates/scribe-server/src/terminal_image_sharing.rs:225-315 (plan_pty_replies, kitty_success_reply, failure_code)`
- `crates/scribe-server/src/terminal_image_mutations.rs:301-310, 286-292 (Put on missing image and invalid crop become log Reject entries)`
- `crates/scribe-server/src/terminal_image_state.rs:3084-3116 (rejection_category), 3065-3082 (sixel_boundary_error)`
- `crates/scribe-server/src/terminal_image_state.rs:2878-2915 (apply_image_boundary already slices the log per boundary)`
- `specs/020-terminal-images/contract.md:109-120`
- `lat.md/terminal-images.md:1103-1105`

**Evidence**

Whether a command succeeded is decided twice. `plan_pty_replies` reads the framing-level commit and answers `;OK` for any final Kitty command that carries an `i=`. Canonical validation then runs in `commit_and_publish`. So `a=p,i=N` for an undefined or evicted image, and `a=T` with an out-of-bounds source rectangle, both record `Reject { ImageNotFound | InvalidDimensions }` for the client diagnostic while the application has already been told `OK`. If `commit_and_publish` itself fails (`Storage`, `SequenceExhausted`), the `OK` replies are still written.

Failure codes are also collapsed. The decoder's `TerminalImageRejectionReason` (19 values) is mapped by `rejection_category` to `GraphicsFailureCategory` (8 values) and then by `failure_code` to three strings: ENOSYS, EINVAL, ENOSPC. The frozen contract table and lat line 1103 also name E2BIG, ETIMEDOUT, ECANCELED, EIO and ENOENT. Grep finds none of those five strings in any crate. Deadline and cancellation come out as ENOSPC and decode failure as EINVAL.

History: f8d4cbc0 ("fix: honor q=2 on Kitty failure replies") already had to thread reply metadata through three files on this path.

**Why it matters**

An application that transmits once and re-places by id relies on ENOENT to know it must retransmit. Scribe evicts at 128 definitions per session, so such an application gets `OK` for an evicted id and shows a blank with no recovery. More generally, any new rejection reason or reply rule needs edits in `rejection_category`, `sixel_boundary_error`, `failure_code` and the mutation layer, and no type forces them to agree.

**What the auditor ruled out**

lat "Exactly-Once PTY Replies" says the planner is pure and runs "while ingress still holds the image lock"; it does not say replies must precede mutation, only that the write happens after the lock is released, which survives this change. The contract table uses "A or B" for some rows, so ENOSPC is acceptable for quota; it is not acceptable for the timeout or decode rows, and ENOENT has no alternative that is emitted. scribe-test asserts the `ImageNotFound` log entry (terminal_image_mutations.rs:252) but no test asserts a reply for it. Grepped fixtures and e2e scripts for the five codes: none.

**Proposed change**

1. In `apply_image_boundary`, alongside `pixels.defined`, collect `rejected: Vec<(TerminalOutputSequence, TerminalImageRejectionReason)>` from the `Reject` entries each boundary appended; return it with the `MutationLog` from `commit_mutations` / `commit_and_publish`.
2. Move `plan_pty_replies` after the commit, as `plan_pty_replies(commit, enabled, &rejected)`: a boundary with a recorded rejection replies with its code instead of OK. A failed commit yields no success replies.
3. Carry the precise reason on server failure boundaries: `TerminalImageBoundary::Failure { framing: GraphicsFailure, reason: TerminalImageRejectionReason }`. Replace `failure_code(GraphicsFailureCategory)` with one exhaustive `const fn kitty_status(reason)` implementing the contract table. `rejection_category` shrinks to the diagnostics mapping only.

**Pinned by**

Existing: tests/e2e/terminal-image-replies-sharing.sh, terminal-image-mutations.sh, and the DA1-ordering assertions in the functional corpus. New cases in terminal_image_replies_sharing.rs: Put on an undefined id replies ENOENT; decode deadline replies ETIMEDOUT; a `q=2` Put on an undefined id stays silent; reply order relative to DA1 is unchanged.

**Enables / depends on**

lat line 1103 becomes true rather than aspirational.

**Reviewer: what was re-checked**

- **Replies precede validation:** `plan_pty_replies(commit, enabled)` runs at ipc_server.rs:12970, before `commit_and_publish` at 12979.
- **Replies survive a failed commit:** the `Err` arm at 12981-12988 returns the already-planned replies.
- **`OK` is unconditional for named commands:** `kitty_success_reply` (terminal_image_sharing.rs:257-286) answers `OK` for any final command with `i=` and never consults canonical state.
- **Validation failures happen later:** a Put on a missing image and an invalid crop become `out.reject(...)` log entries during the mutation phase (terminal_image_mutations.rs:281, 291, 304-307, 391, 397).
- **The funnel counts are right:** 19 rejection reasons (lat 1095-1101) map to 8 categories in `rejection_category` (terminal_image_state.rs:3084-3116) and then to exactly ENOSYS, EINVAL and ENOSPC in `failure_code` (terminal_image_sharing.rs:304-315).
- **Five contract codes are never emitted:** grep finds no E2BIG, ETIMEDOUT, ECANCELED, EIO or ENOENT literal in any crate's reply path. Frozen contract.md:115-116 requires ETIMEDOUT or ECANCELED for deadline and cancel, and EIO or ENOENT for decode failure and missing image.
- **Nothing documents the order as deliberate:** lat 754-760 says only that planning and commit both happen under the image lock.
- **Tracking:** not in `.beads`. f8d4cbc0 exists and is on this path.

**Reviewer: corrections**

- `invalid_dimensions` deviates too. It maps to MalformedControl and so EINVAL (terminal_image_state.rs:3104-3106), where contract.md:114 says E2BIG or ENOSPC. That makes four contract rows affected, not three.
- Only ENOSYS is pinned by any probe (scribe-test terminal_image_replies_sharing.rs:354), so correcting the others breaks no existing assertion.
- Practical exposure is narrower than implied, since most Kitty clients test only for `OK`. The concrete user-visible case is `OK` returned for a Put on an evicted or undefined id.

**Reviewer: assessment of the proposal**

Feasible.

- `TerminalImageBoundary` is not serialised (it derives only Debug, PartialEq and Eq at terminal_image_state.rs:1304), so adding a `reason` is not a wire change.
- `apply_image_boundary` already slices the log per boundary (2885, 2907), so collecting Reject entries by sequence is natural.
- The planner stays pure with the extra input, which preserves the exactly-once property in lat.

**Costs:**
- Returning rejections changes `commit_mutations` and `commit_and_publish`, which have about 14 call sites across ten scribe-test probes.
- The 11 `TerminalImageBoundary::Failure` match sites need updating.
- Someone must choose one code where the contract says "A or B".

**Smaller first slice:** do steps 1 and 2 only, mapping a recorded rejection through the existing `failure_code` and suppressing success replies when the commit fails. That removes the false `OK` without widening the type. The exhaustive status table can follow as a contract-conformance change.

This is an observable PTY behaviour change, verifiable only through the Docker reply probes.

## img-legacy-slots-5: Five legacy single-slot storage fields sit beside the real retention map: two are dead, three are written only for test telemetry and keep freed images charged

- **Lane:** maintainability (state-machine clarity / vestigial state / test-only state in production)
- **Reviewer verdict:** Partially confirmed; value 3/5; effort L; regression risk medium
- **Auditor scores:** Interest 3/5, Exposure 3/5, confidence 5/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/terminal_image_state.rs:1437-1441 (pending_kitty_storage, completed_kitty_storage, sixel_body_storage, kitty_decoded_storage, sixel_decoded_storage)`
- `crates/scribe-server/src/terminal_image_state.rs:1452, 1461 (canonical_rgba, read_decoded: the real owners)`
- `crates/scribe-server/src/terminal_image_state.rs:1670-1672, 2475, 2618-2625, 2648 (slot writes; full Sixel body copy at 2618)`
- `crates/scribe-server/src/terminal_image_state.rs:1837-1846, 1892-1903, 1907-1942 (only readers: release, holds_image_resources, storage_ownership, validation digests)`
- `crates/scribe-server/src/terminal_image_state.rs:833-943 (OwnedImageStorage, StagedStorage, StagedDecodeStorage)`
- `lat.md/terminal-images.md:606-633`

**Evidence**

`SessionTerminal` carries seven retention fields. An exhaustive grep shows:
- `pending_kitty_storage` and `completed_kitty_storage` are only ever assigned `None`; they are dead.
- `sixel_body_storage`, `kitty_decoded_storage` and `sixel_decoded_storage` are written on every decode and read only by `storage_ownership()`, `validation_storage_digests()` and `holds_image_resources()`. The first two have no production caller; all their callers are scribe-test (57 references in terminal_image_accounting.rs and terminal_image_transfer_lifecycle.rs).

The slots predate the retention map: they came in with a61301bb, and `canonical_rgba` arrived in 1176e0be. The pixel-ownership logic then needed two fixes on the same day, 758095de ("publish committed image pixels") and 196b2c40 ("publish every image definition committed in one read"), plus beads scribe-aq1.27.

Production cost: `stage_sixel_event` allocates and copies every Sixel payload (up to 16 MiB) into `sixel_body_storage` for no production reader. The two decode slots each hold an `Arc` to the newest decode, so after delete, eviction, ED2 or RIS removes that image from `canonical_rgba`, up to 64 MiB per protocol stays charged until the next decode of the same protocol. lat line 615 says the shared lease is "what makes eviction, delete, erase, reset, and the master switch free the pixels"; only the master switch and close actually clear the slots.

**Why it matters**

Anyone changing pixel ownership (per-image sharing, byte-pressure eviction, the mobile pull path) must reason about three owners of one buffer and keep `release_retained_storage`, `holds_image_resources`, `StagedRead` and two `Staged*::apply` enums in step. The slots also make "is this session holding image memory" true for images canonical state no longer has, which is what keeps `release_for_policy_disable` firing and the ledger off from the scene by up to about 144 MiB.

**What the auditor ruled out**

lat "Retained Canonical Pixels" documents the slot and the map sharing one `Arc`, and "Exact Requested Storage Accounting" documents "Replacement reserves the simultaneous old-plus-requested-new peak". So the slots are known and intended as accounting evidence; nothing documents a production reader, and grep confirms there is none. I checked that `read_decoded` already keeps the per-read decodes alive until `retain_committed_rgba` pairs them, so the slots are not needed for pairing. Not tracked in `.beads`.

**Proposed change**

Delete the five slot fields, `OwnedImageStorage`, `StagedStorage`, `StagedDecodeStorage`, and the `sixel_body` / `kitty_decoded` / `sixel_decoded` members of `StagedRead`. `StagedRead.decoded`, `read_decoded`, `canonical_rgba` and `pending_kitty_decode` become the whole ownership story. Reduce `ImageStorageOwnership` and `ImageStorageDigests` to `pending_kitty` plus a `retained_rgba` total computed from `canonical_rgba`. Drop `StorageClass::CanonicalSixel`, or keep the enum index reserved if evidence schemas pin it. Update the accounting and transfer-lifecycle probes to assert through the ledger class counters and `canonical_rgba` totals, and update the lat paragraphs at 606-633.

**Pinned by**

Existing: the inline `retained_publication_tests` (terminal_image_state.rs:3792-3870) pin publication from retained pixels; tests/e2e/terminal-image-accounting.sh, terminal-image-transfer-lifecycle.sh and terminal-image-handoff.sh pin the ledger. New assertion: after a hard delete of the only image, the session `requested_current` returns to its pre-image value. It does not today.

**Enables / depends on**

Prerequisite simplification for img-orphan-definitions-2 follow-up (byte-pressure eviction) and for img-kill-switch-decode-3's retention assertion.

**Reviewer: what was re-checked**

The facts hold by exhaustive grep.

- **Two fields are dead:** `pending_kitty_storage` and `completed_kitty_storage` are only ever assigned `None` (terminal_image_state.rs:1499-1500, 1838-1839). Their reads at 1897-1898, 1917-1918 and 1937 always see `None`.
- **Three are write-only in production:** `sixel_body_storage`, `kitty_decoded_storage` and `sixel_decoded_storage` are written at 1670-1672 and cleared at 1841-1843. Their only readers are `holds_image_resources` (1899-1901), `storage_ownership` (1919-1924) and `validation_storage_digests` (1938-1940). The latter two have no production caller.
- **The Sixel body copy is real waste:** `stage_sixel_event` allocates and copies every Sixel payload at 2618-2624 for no production reader.
- **Freed images stay charged:** the two decode slots keep an `Arc` to the newest decode, so it remains charged after `retain_committed_rgba` (2698-2699) drops it from the map.
- **The slots are documented, with no stated purpose:** lat 612-617 and 620-621 mention them but give no production reason.
- **Tracking:** not in `.beads`. Evidence fixtures under tests/e2e do not name these fields.

The part that fails is the claim that removal is behaviour-preserving; see corrections.

**Reviewer: corrections**

- **Not behaviour-preserving at the ledger level.** The auditor's own new assertion ("it does not today") shows this. Removing the slots changes current and peak counters, removes the CanonicalSixel reservation site, and removes the old-plus-new overlap during replacement.
- **Those effects are specified and asserted.** lat 443 and 468-470 and specs/021 plan.md:68 name them, and terminal_image_accounting.rs (3,999 lines) asserts them with about 55 direct references to the slot fields plus the CanonicalSixel validation-rejection scenarios.
- **The total is capped.** "About 144 MiB" is bounded by the 128 MiB session ledger.

**Reviewer: assessment of the proposal**

Production risk is low because nothing in production reads the slots. The cost is in the probes and lat, so this is closer to L than M. It also overlaps finding 1 step 2 and finding 7, which edit the same probe.

**Suggested slicing:**
1. Delete the two dead fields and the always-zero `completed_kitty_*` members. This is compile-checked, and the only fallout is deleting assertions that compare to 0.
2. Stop copying the Sixel body. This removes the CanonicalSixel class site and its validation target, which needs an owner decision.
3. Drop the two decode slots so `read_decoded` and `canonical_rgba` are the only owners, then fix `holds_image_resources`.

`StorageClass::CanonicalSixel` is indexed into a fixed class array; keep the index reserved.

Not validated by `cargo test`: only the three inline `retained_publication_tests` cover this area.

## img-framer-field-lists-6: Framer active-string state and Kitty control fields are hand-copied across parallel types and conversion sites the compiler does not check

- **Lane:** maintainability (change amplification / hand-mirrored types)
- **Reviewer verdict:** Partially confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 2/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-pty/src/graphics_framing.rs:932-941 (ActiveString)`
- `crates/scribe-pty/src/graphics_framing.rs:958-967 (FramerStateSnapshot::Active)`
- `crates/scribe-pty/src/graphics_framing.rs:990-999 (PartialFramerState::Active)`
- `crates/scribe-pty/src/graphics_framing.rs:1117-1126 (try_clone), 1210-1231 (rollback_staged), 1251-1262 (begin_transaction), 1303-1312 (preserve_active), 1335-1344 (export_partial), 1375-1397 (restore_partial)`
- `crates/scribe-pty/src/graphics_framing.rs:439-463 (KittyCommand), 467-488 (KittyCommandControls)`
- `crates/scribe-pty/src/graphics_framing.rs:510-533 (controls), 552-578 (adopt_transfer_controls), 588-609 (accepts_continuation)`

**Evidence**

The seven metadata fields of an active control string (start, kind, control_bytes, pending_escape, kitty_payload_started, kitty_payload_bytes, failure) are spelled out in three type definitions and six conversion sites.

The twenty Kitty controls are declared in both `KittyCommand` and `KittyCommandControls`, then listed again in `controls()`, `adopt_transfer_controls()` (field-by-field assignment) and `accepts_continuation()` (a 20-term conjunction keyed by control letter). The clone report flags the pair: dups.txt [PP] graphics_framing.rs:440-456 == 468.

`adopt_transfer_controls` and `accepts_continuation` are not struct literals, so a field added to the two structs and missed there compiles cleanly.

History: f8d4cbc0 ("fix: honor q=2 on Kitty failure replies") had to thread `quiet` through this set, and the lat note that a split transfer's final boundary must carry "that first command's controls ... rather than the last chunk's defaults" records the bug class these lists exist to prevent.

**Why it matters**

Adding one parser-state field (for example to support another protocol key or a new recovery rule) means nine edits in the framer. Missing `rollback_staged` silently corrupts state on a rejected read; missing `export_partial` loses it across an upgrade. Adding one Kitty control means six edits. Missing `accepts_continuation` accepts a conflicting continuation chunk; missing `adopt_transfer_controls` publishes the last chunk's default for that control.

**What the auditor ruled out**

`PartialFramerState` and `KittyCommandControls` are `Serialize` and travel in the handoff payload (terminal_image_handoff.rs:55-66), so their shape must not change; the proposal leaves both untouched. `KittyCommand` is not serialised. The lat framing section does not prescribe the internal representation. Exposure is modest: graphics_framing.rs has 7 commits and v1 is a frozen subset.

**Proposed change**

1. Introduce `#[derive(Clone)] struct ActiveMeta { start, kind, control_bytes, pending_escape, kitty_payload_started, kitty_payload_bytes, failure }`. `ActiveString` becomes `{ meta: ActiveMeta, body: RetainedVec }` and `FramerStateSnapshot::Active` becomes `{ meta: ActiveMeta, len: usize }`. `try_clone`, `preserve_active`, `begin_transaction` and `rollback_staged` reduce to `meta.clone()`. Keep the `PartialFramerState::Active` wire shape and convert in exactly two exhaustive-destructuring functions (export and restore), so a new field is a compile error there.
2. Embed the controls: `KittyCommand { controls: KittyCommandControls, chunk_state, control_mask, payload }` with `Deref<Target = KittyCommandControls>` or accessors. `controls()` becomes a copy and `adopt_transfer_controls` becomes `self.controls = controls`. Rewrite `accepts_continuation` over a single `const CONTROL_KEYS: [(u8, fn(&KittyCommandControls, &KittyCommandControls) -> bool); 20]` table shared with `apply_kitty_control`'s key set.

**Pinned by**

tests/e2e/terminal-image-framing.sh (every fixture at every two-chunk split and one byte per read), terminal-image-accounting.sh (rollback preserves length, capacity, digest and offset), terminal-image-handoff.sh (export/restore partial), the Kitty continuation cases in terminal-image-transfer-lifecycle.sh, and the inline tests at graphics_framing.rs:2389-2454. Golden MessagePack fixtures in tests/e2e/fixtures/terminal-images/ipc.json guard the wire side.

**Reviewer: what was re-checked**

The counts are right.

- **Active-string fields:** seven metadata fields in `ActiveString` (graphics_framing.rs:932-941), `FramerStateSnapshot::Active` (958-967) and `PartialFramerState::Active` (990-999).
- **Six conversion sites:** 1117-1126, 1211-1231, 1253-1262, 1303-1312, 1335-1344 and 1375-1397.
- **Kitty controls:** twenty fields in both `KittyCommand` (439-463) and `KittyCommandControls` (467-488), listed again in `controls()` (510-533), `adopt_transfer_controls` (557-577) and `accepts_continuation` (589-608).
- **Clone report:** dups.txt line 17 flags the pair.

The central claim for the `ActiveString` half is wrong. Every one of those sites builds `ActiveString`, the snapshot or the partial with a full struct literal and no `..` base. Adding a field to any of the three types is a compile error at each site. `rollback_staged` uses `..` only in the pattern, and its `ActiveString` literal still forces the new field. So "missing `rollback_staged` silently corrupts state" and "missing `export_partial` loses it across an upgrade" cannot happen.

The Kitty half is real but narrow. `adopt_transfer_controls` is field-by-field assignment and `accepts_continuation` is a hand-written conjunction, so a twenty-first control missed there compiles.

Exposure is low: v1 is frozen (contract.md:3-5 requires a new contract version to extend it) and the file has 7 commits.

**Reviewer: corrections**

- The `ActiveString`, snapshot and partial sites are compiler-checked. They are boilerplate, not a silent-divergence risk.
- Only two functions are unchecked: `adopt_transfer_controls` and `accepts_continuation`.
- "Nine edits" for a new parser field is nine compiler-guided edits.

**Reviewer: assessment of the proposal**

The full refactor is more than the risk warrants.

- An `ActiveMeta` extraction replaces compile-checked literals with `.clone()`, for no safety gain.
- Embedding the controls behind `Deref` changes the public field surface of `KittyCommand`, which the server and scribe-test read directly, and changes its derived Debug and PartialEq shape.
- A function-pointer table for `accepts_continuation` is a logic rewrite checked only by Docker framing and transfer-lifecycle probes. `cargo test` has three unrelated inline tests in this file.

**Smaller change with nearly all the payoff:** in `adopt_transfer_controls` and `accepts_continuation`, destructure exhaustively first (`let KittyCommandControls { action, format, ..all twenty.. } = controls;`, no `..`). A new field then fails to compile, and an unused binding trips clippy `-D warnings`. That is roughly 40 lines, behaviour-preserving and fully compiler-validated.

Marked not automatable for the proposal as written; the narrowed version would be.

## img-validation-ctors-7: Nine copy-pasted validation policy constructors and a fault-injection layer live inside the production ledger

- **Lane:** maintainability (test-suite drag / test-only hooks in production paths)
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 2/5, confidence 5/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-server/src/terminal_image_state.rs:1004-1016 (TerminalImageProcessPolicy: four storage_validation_* fields)`
- `crates/scribe-server/src/terminal_image_state.rs:1038-1287 (v1 plus nine with_*_for_validation constructors)`
- `crates/scribe-server/src/terminal_image_state.rs:1472-1482 (unpacks the four fields into StorageValidation)`
- `crates/scribe-server/src/terminal_image_state.rs:2625 (record_validation_stage called on the production Sixel path)`
- `crates/scribe-image-decode/src/lib.rs:146-198 (validation fault types, Barrier pause)`
- `crates/scribe-image-decode/src/lib.rs:228-273, 323-351, 578-588 (fault seeding in DecodeStorage::new, validate_reservation, pause, validation_result)`

**Evidence**

Each of the ten constructors is a full 11-field struct literal differing in one to three fields; dups.txt reports the [PP] clones inside the file (1041-1051 == 1274, 1142-1151 == 1254, 1043-1052 == 1101).

Receipt for fan-out: 0d9a3bbc ("enforce mandatory decode scheduling") added the line `decode_scheduler: v1_decode_scheduler(),` to nine constructors in one commit, and 656f3be1 did the same for `generation_ceiling`.

Production crates outside scribe-test hold 29 functions named `*_for_validation` or `validation_*`; 18 are in terminal_image_state.rs and 5 in scribe-image-decode. scribe-test has 59 call sites of the constructors.

The ledger's `reserve` path evaluates a validation filter on every reservation, and `DecodeStorage` can block on two `std::sync::Barrier`s (`pause_validation_reservation`) while the caller holds the process-wide gate. That is reachable only through `with_paused_storage_rejection_for_validation`.

**Why it matters**

Every new policy field is a ten-site edit; every new fault kind adds a field to the policy, a field to `StorageValidation` and a constructor. The fault and pause machinery is part of the type every production session instantiates, so a ledger refactor (for example removing the gate in img-decode-gate-1) has to carry the injection points along.

**What the auditor ruled out**

lat "Exact Requested Storage Accounting" states that "An immutable validation observer forces extra reported capacity through framer and canonical allocation paths" and that the Docker probes drive the production crate through scribe-test. Fault injection through the real types is therefore a deliberate verification strategy, and this finding does not propose removing it. Cargo-feature gating was considered and rejected: `cargo build --workspace` would unify the feature on through scribe-test. I confirmed production only ever calls `v1()` (ipc_server.rs:9398, attach_flow.rs:471).

**Proposed change**

Keep the capability, remove the duplication.
1. Store one `validation: StorageValidation` on the policy instead of four parallel `Option` fields, and pass it straight to `DecodeStorage::new`.
2. Add a private `fn v1_base() -> Self` and rewrite each `with_*_for_validation` as `Arc::new(Self { <changed fields>, ..Self::v1_base() })`, three to six lines each.
3. In scribe-image-decode, move the fault types, `validate_reservation`, `pause_validation_reservation`, `validation_result` and the `validation_*` accessors into a child module `validation.rs` behind one `Option<Box<ValidationHooks>>` on `DecodeStorage`, so the production path is a single `is_none()` branch and the hooks are greppable as one unit.

**Pinned by**

scribe-test compiles against all nine constructors; tests/e2e/terminal-image-accounting.sh (fault, snapshot-fault, paused-rejection and capacity-observer scenarios) and terminal-image-scheduler.sh (`with_decode_ceilings_for_validation`) exercise each one.

**Enables / depends on**

Makes img-decode-gate-1 step 2 smaller: the pause hook is the only consumer of the gate's blocking semantics.

**Reviewer: what was re-checked**

- **Four parallel validation fields:** `TerminalImageProcessPolicy` has four `storage_validation_*` Options (terminal_image_state.rs:1011-1014) that `SessionTerminal::new` repacks into `StorageValidation` (1476-1481).
- **Near-identical literals:** the constructors at 1038-1287 are full 11-field struct literals differing in one to three fields.
- **Co-change receipts verified:** 0d9a3bbc added `decode_scheduler: v1_decode_scheduler()` nine times, and 656f3be1 added `generation_ceiling: u64::MAX` ten times.
- **Production uses only `v1()`:** ipc_server.rs:9398 and attach_flow.rs:471.
- **Hooks sit on the production path:** `validate_reservation` runs on every `reserve` (scribe-image-decode/src/lib.rs:280, 323-338). `pause_validation_reservation` blocks on two Barriers (340-351) and is reachable only through `with_paused_storage_rejection_for_validation` (1215-1245). `record_validation_stage` is called on the production Sixel path (2625).
- **Deliberate strategy, which the finding respects:** lat 459-460 and 468-473 document fault injection through the real types.
- **Tracking:** not in `.beads`.

**Reviewer: corrections**

- There are ten `with_*_for_validation` constructors, not nine (`grep -c` gives 10), so eleven literals including `v1()`.
- scribe-test has 58 constructor call sites, not 59.
- I count 26 `*_for_validation` or `validation_*` functions in production crates, not 29: 18 in terminal_image_state.rs, 4 in scribe-image-decode, 2 in kitty_decode.rs, and 1 each in graphics_framing.rs and terminal_image_handoff.rs.
- Churn is low and front-loaded: 16 commits since July, 3 since mid-August. The auditor's 2/2 rating is right.

**Reviewer: assessment of the proposal**

- **Step 1** (one `validation: StorageValidation` field) is a clean, compile-checked field move.
- **Step 2** (`..Self::v1_base()`) is behaviour-preserving if done carefully, but struct-update syntax is exactly where a missed override compiles silently. The paused constructor, for example, uses `u64::MAX` limits (1227-1228). The constructors' only consumers are Docker probes that PR CI does not block on, so a slip would surface late. Leave `v1()` as an explicit literal so the production policy is untouched.
- **Step 3** touches the production `reserve` path and `DecodeStorageLease`, which carries its own `snapshot_fault` copy (lib.rs:317, 597). It is worthwhile mainly if finding 1's gate removal goes ahead.

Low value on its own; fold it into whichever of findings 1 or 5 is done first, since they edit the same probes.

Not fully validated by `cargo test`, hence not automatable as a whole. Step 1 alone would be.

## img-decoder-in-common-8: The untrusted-input Kitty decoder lives in scribe-common, so every binary's dependency closure carries flate2 and the vendored PNG fork

- **Lane:** maintainability (architecture: stable shared crate depending on a server-only subsystem)
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 2/5, confidence 5/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-common/src/kitty_decode.rs:1-12 (imports flate2, scribe_image_decode, scribe_png_decoder)`
- `crates/scribe-common/src/lib.rs:10 (pub mod kitty_decode)`
- `crates/scribe-common/Cargo.toml:24-27 (base64, flate2, scribe-image-decode, scribe-png-decoder)`
- `crates/scribe-server/src/terminal_image_state.rs:33-36 and crates/scribe-server/src/terminal_image_handoff.rs:23 (the only non-test users)`

**Evidence**

`scribe_common::kitty_decode` is used by scribe-server (two files) and scribe-test (five files) and nowhere else. Inside scribe-common, `flate2`, `scribe_png_decoder` and `scribe_image_decode` are referenced only by kitty_decode.rs.

scribe-common is a dependency of scribe-client, scribe-cli, scribe-hook-helper, scribe-pty, scribe-server and scribe-test, so the decoder and its vendored fork are in the build graph of the per-hook helper binary and the CLI.

The module's own dependencies on scribe-common are three types (`ImageLimitName`, `ImageLimits`, `TerminalImageRejectionReason`), all re-exported from scribe-remote-core.

**Why it matters**

Any edit to the decoder or to `third_party/image-png-decoder` invalidates scribe-common and therefore rebuilds every crate. The trust-boundary statement "decoding happens only in the server" is not visible in the crate graph, and a future client-side use would compile without anyone deciding to allow it.

**What the auditor ruled out**

I checked whether a protocol type in scribe-common needs `KittyTransferState`: it does not; the only holder is `PendingKittyHandoff` in the server's terminal_image_handoff.rs. lat anchors `[[crates/scribe-common/src/kitty_decode.rs#KittyTransfer]]` twice and must be updated with `lat check`. decoder-decision.md and the kitty-decode evidence JSON name dependency versions, not this module path (not exhaustively verified). File churn is low (4 commits), so this is a small one-off win rather than recurring interest.

**Proposed change**

Move the file to `crates/scribe-server/src/kitty_decode.rs` and export it from the server lib next to `terminal_image_state`. Change imports in the two server files and five scribe-test files from `scribe_common::kitty_decode` to `scribe_server::kitty_decode`. Remove `flate2`, `scribe-image-decode` and `scribe-png-decoder` from crates/scribe-common/Cargo.toml (cargo machete in pre-commit will confirm; keep `base64` if another module uses it). Update the two lat anchors.

**Pinned by**

tests/e2e/terminal-image-kitty-decode.sh (scribe-test kitty-decode: RGB, RGBA, zlib, PNG and adversarial cases), terminal-image-transfer-lifecycle.sh, terminal-image-handoff.sh (`KittyTransfer::export` / `restore`).

**Reviewer: what was re-checked**

- **The decoder's imports:** kitty_decode.rs:3-12 imports base64, flate2, scribe_image_decode and scribe_png_decoder, plus three types from `crate::terminal_images`.
- **Sole user of those dependencies in scribe-common:** grep finds no other use of flate2, scribe_png_decoder, scribe_image_decode or base64 in crates/scribe-common/src. Cargo.toml:24-27 declares all four.
- **Users of the module:** scribe-server (terminal_image_state.rs, terminal_image_handoff.rs) and five scribe-test files (main.rs, kitty_decode.rs, terminal_image_accounting.rs, terminal_image_server_state.rs, terminal_image_transfer_lifecycle.rs).
- **Precedent:** the Sixel decoder is already a direct scribe-server dependency (crates/scribe-server/Cargo.toml:301).
- **No documented reason for the location:** lat 1329 and specs/021 plan.md:25 only name the path.
- **lat anchors:** exactly two (lat.md/terminal-images.md:1033, 1329).
- **Tracking:** not in `.beads`.

The module cannot move into scribe-image-decode, because scribe-png-decoder depends on that crate for `DecodeStorage`. scribe-server is the right home.

**Reviewer: corrections**

- `base64` is also used only by kitty_decode.rs inside scribe-common. It should be removed too, not conditionally kept.
- scribe-server does not currently depend on flate2, base64 or scribe-png-decoder (it has only scribe-image-decode and icy-sixel-decoder), so the move must add all three there.
- scribe-client depends on scribe-server (crates/scribe-client/Cargo.toml:44). The move therefore does not take the decoder out of the client's build graph and does not make client-side use a compile error. It removes it from the scribe-cli, scribe-hook-helper and scribe-pty closures only, so the trust-boundary argument is weaker than stated.
- The file has had 4 commits; the payoff is build-graph hygiene.

**Reviewer: assessment of the proposal**

A pure module move: no logic change and no wire change. `KittyTransferState`'s MessagePack encoding does not depend on its Rust path.

**Steps:**
- `git mv` the file to crates/scribe-server/src/kitty_decode.rs and add `pub mod` in the server lib;
- change `crate::terminal_images` to `scribe_common::terminal_images`;
- update 2 server imports and 5 scribe-test imports;
- move four dependencies from scribe-common to scribe-server;
- update the two lat anchors and run `lat check`.

The in-file `// @lat:` comments travel with the file. The compiler, clippy and cargo machete validate it fully. Neither ratchet script reads these files. Low value, but cheap and safe.

## Examined and found sound

- kitty_decode `inflate_rfc1950` (kitty_decode.rs:638-725) is not a hand-written inflate: it drives `flate2::Decompress` in 4,096-byte steps so output can be charged to `DecodeBudget`, checked against `max_inflated_bytes`, and grown through leased buffers. The lens premise is refuted; lat "Bounded Kitty Normalization" documents it.
- The two vendored decoders (third_party/icy-sixel-decoder, image-png-decoder) are deliberate decoder-only forks with recorded upstream revisions and checksums, taking `DecodeBudget` and `DecodePermit` for cooperative cancellation and leased allocation. Stock `png`, `image` and `icy_sixel` expose no such hook (lat "Bounded Decode Decision"), so the forks are not droppable without losing the trust budget.
- `terminal_image_renderer_probe.rs` (1,093 lines in the client binary behind `--terminal-image-renderer-probe`) must live in the bin crate because it drives the bin-private `TerminalElement`. The Linux visual gate and the native macOS Metal gate both launch the shipped binary with that flag (tests/e2e/visual/terminal-image-renderer.sh:109, tests/native-macos/terminal-images-metal.sh:383). It is inert otherwise; the cost is two probe-only fix commits out of six.
- `image_sharing_probe.rs` (128 lines) is a thin facade exposing real `AttachedSinks` operations to scribe-test and is called by no server path. It widens visibility of about twelve ipc_server items but re-implements nothing.
- `DecodeStorage` lock ordering is consistent: every path (reserve, record_allocation_attempt, reconcile_observed, counters, checkpoint, rollback, lease Drop) takes the process ledger and then the session ledger, and none awaits. No deadlock found.
- `DecodeScheduler` in isolation is sound: FIFO head-only admission, a ticket's Drop removes its waiter and notifies, a permit's Drop releases its bytes. The problem is that production cannot reach its queue (img-decode-gate-1), not its logic.
- `KittyTransfer` begin/commit/rollback (kitty_decode.rs:307-369) keeps the pre-growth buffer as `original_decoded` and truncates otherwise; counters restore exactly.
- Framer error paths put `self.state` back before returning a push rejection (graphics_framing.rs:1572-1575, 1663-1666, 1783-1786, 1817-1819) and call `preserve_*` before consuming a pre-transaction buffer, so `rollback_staged` normally finds what its snapshot expects.
- `terminal_image_scene.rs` in the client is a three-line re-export of `scribe_remote_core::image_scene`; the 1,093 lines the task brief attributes to it are the renderer probe.
- Chunking appears twice (`publication::define` at 234-254 and `replay::chunk_definition` at 189-216) and burst reassembly appears on the server (`stage_handoff_records`) and the client (`apply_replay`). These are about 20-line copies over a frozen wire record with different outputs, with no evidence of co-change beyond their creation. Not worth abstracting.
- `ReplayPlanCounters`, `ExportedSessionImages` and `HandoffImageCounters` repeat five counters field by field; that is payload-free evidence plumbing with one writer each, not duplicated accounting state.
- `MAX_CONTROL_STRING_BYTES` / `MAX_KITTY_CHUNK_PAYLOAD_BYTES` (graphics_framing.rs:20-23) and `DecodeLimits::terminal_images_v1` restate `ImageLimits::V1` values. The values are frozen by contract and asserted by the contract probe, so the duplication carries no change cost.

## Not covered

- Not read in full: the grid observer `Handler` implementation (terminal_image_state.rs:66-826); the Kitty/Sixel control parsers (graphics_framing.rs:2039-2454); the second half of gpui_image_lifecycle.rs (400-535) and most of terminal_image_renderer_probe.rs beyond structure and wiring; scribe-remote-core image_scene.rs (973 lines, outline only); the wire types in scribe-remote-core terminal_images.rs (limits and placement geometry only).
- Not read: handoff.rs version gating (v6/v7); I relied on the lat description.
- Not inspected: internals of the vendored decoders, the scribe-test probes (grep only), and the 25 terminal-image e2e shell gates.
- Nothing was executed. Decode durations in img-decode-gate-1 are the configured ceilings plus the 74 ms figure from performance-review.md, not measurements. The long-session exhaustion in img-orphan-definitions-2 is derived from code paths and limits, not reproduced.
- One edge seen but not pursued: if `preserve_candidate` / `preserve_active` fails its clone under storage pressure, the original buffer is dropped and `rollback_staged` reports `InternalInvariant` instead of the original rejection, leaving the framer in Ground.
