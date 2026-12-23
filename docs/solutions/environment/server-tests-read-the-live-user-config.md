---
title: Server tests read the live user config, so a settings change turns main red
date: 2026-08-28
component: crates/scribe-server/src/ipc_server.rs, ~/.config/scribe/config.toml
tags: [tests, config, singleton-collision, pre-commit, flaky, ai-ed3, preserve-ai-scrollback]
problem_type: environment
---

## Problem

Mid-run, `cargo test --workspace` went red on `main` with no new commit:

```text
---- ipc_server::tests::suppressed_ai_ed3_forwards_filtered_output_without_scroll_bottom
assertion failed: matches!(first, ServerMessage::PtyOutput { session_id: id, data }
    if id == session_id && data.windows(4).all(|window| window != b"\x1b[3J")
    && data.ends_with(b"beforeafter"))
test result: FAILED. 371 passed; 1 failed
```

The same commit had been green forty minutes earlier and nothing in the tree
had changed. Because `.pre-commit-config.yaml:61-66` runs `cargo test
--workspace` on any staged Rust file, and `--no-verify` is refused, this
blocked every further commit in the repository.

Two plausible theories were wrong and cost real time:

- **Load-induced PTY read fragmentation.** The machine was at load ~24, so the
  first guess was that the reader returned a partial buffer. Accumulating
  `PtyOutput` frames until the payload completed did not fix it — the loop just
  timed out at 3s instead of failing instantly.
- **A newly landed change.** The failure was first reported by a worker as its
  own. It reproduces identically on a clean checkout with none of that work
  applied.

A debug dump of the frame settled it. The single frame already carried the
whole input, unfiltered, `\x1b[3J` included:

```text
DEBUG frame=[27,93,49,51,51,55,...,98,101,102,111,114,101,27,91,51,74,97,102,116,101,114]
                                        b e f o r e   ESC [  3  J  a f t e r
```

The bytes never fragmented. AI ED 3 suppression simply was not running.

## Root cause

The test builds its session through the production path, and that path reads
the developer's real config file.

`load_shared_scrollback_state` (`crates/scribe-server/src/ipc_server.rs:9169`)
seeds each session's `preserve_ai_scrollback` flag from
`load_preserve_ai_scrollback_setting` (`:11346`), which calls
`scribe_common::config::load_config()` and returns
`config.terminal.ai_session.preserve_ai_scrollback`. It falls back to `true`
only when the config cannot be read at all.

The shared test helper `live_session_with_sink` (`:16281`) constructs sessions
through that same path, so every one of its callers silently inherited whatever
`~/.config/scribe/config.toml` happened to say. The struct default is `true`
(`crates/scribe-common/src/config.rs:924`), which is why this had never been
noticed — until the file on disk said otherwise:

```toml
preserve_ai_scrollback = false
```

With the flag false, AI ED 3 suppression is correctly disabled, the raw bytes
are forwarded, and `suppressed_ai_ed3_forwards_filtered_output_without_scroll_bottom`
(`:16184`) fails. Production behaviour was right the whole time; the test was
asserting against a setting it did not control.

The config file's mtime was two minutes after the last green run. This is the
`AGENTS.md` SINGLETON COLLISION hazard — dev binaries sharing config and state
with an installed Scribe — reaching all the way into unit tests.

## Fix

Pin the ambient value in the shared helper rather than in the one failing test,
so none of its callers depend on developer configuration
(`crates/scribe-server/src/ipc_server.rs:16348`):

```rust
// Do not inherit the developer's ~/.config/scribe/config.toml.
session.preserve_ai_scrollback.store(true, std::sync::atomic::Ordering::Relaxed);
```

`true` is deliberately the same default `load_preserve_ai_scrollback_setting`
falls back to when the config is unreadable. Landed as commit `05cc12b`, bead
`scribe-boug`; verified by five consecutive passes with
`preserve_ai_scrollback = false` still set on disk.

## Session start no longer reads the config file

The pins above were a convention: every helper had to remember them, and two
of the three other values the same path read were never pinned. The cause is
now removed instead. `SessionManager` carries the config's per-session values
as `SessionDefaults` (clamped scrollback depth, `preserve_ai_scrollback`, the
OSC 52 clipboard policy), written at startup and by each applied
`ConfigReloaded`, and stamps a copy on every session it creates or restores.
`start_session` seeds the session's shared flags and its reader's clipboard
policy from that stamp. `load_shared_scrollback_state`,
`load_preserve_ai_scrollback_setting`, `load_scrollback_lines_setting` and
`load_clipboard_policy_snapshot` are deleted, and both pins in
`live_session_with_sink` went with them: a session built by
`SessionManager::restore_from_handoff(.., scrollback)` starts from the config
struct's own defaults at that depth, whatever is on disk.

A test that needs other values passes them explicitly through
`SessionManager::restore_with_defaults` (see `live_session_from_defaults` in
`ipc_server.rs`).

## Remaining ambient reads

One read is left on the path a test can reach:
`terminal.env_persistence.enabled`, read by `env_persistence_enabled` inside
`SessionManager::create_session`. It is deliberately still a disk read. It is
one half of a pair with the `EnvChanged` gate in `hook_ingress.rs`, which
re-reads the file on every event so that disabling the feature stops persist
writes even if no client sends `ConfigReloaded`; both fail safe to `false`.
Serving the spawn half from the last applied config while the ingress half
reads the file would let them disagree about one shell, so they move together
or not at all.

Three tests create sessions through dispatch and so reach it:
`a_create_answer_and_a_create_refusal_name_the_request_they_answer`,
`a_fresh_remote_window_can_create_its_first_terminal_then_tabs_and_panes` and
`explicit_close_forgets_the_sessions_env_store_state`. None names an env
envelope, so the value only chooses the `SCRIBE_ENV_PERSIST` variable of the
short-lived process each one spawns, and none asserts on it.

To check on Linux, where the config directory follows `XDG_CONFIG_HOME`, run
the suite against a hostile config:

```bash
mkdir -p /tmp/hostile/scribe
printf '[terminal]\nscrollback_lines = 1\npreserve_ai_scrollback = false\n\n[terminal.clipboard]\nread_mode = "deny"\nwrite_mode = "deny"\n\n[terminal.env_persistence]\nenabled = true\n' \
  > /tmp/hostile/scribe/config.toml
XDG_CONFIG_HOME=/tmp/hostile cargo test -p scribe-server
```

It passes with no pin in any helper. To see exactly which tests still open the
file, trace the test binary that run built (single-threaded, so each open
lands under the test that made it):

```bash
cd crates/scribe-server
XDG_CONFIG_HOME=/tmp/hostile strace -f -qq -e trace=openat \
  -P /tmp/hostile/scribe/config.toml \
  ../../target/debug/deps/scribe_server-<hash> --test-threads=1
```

On 2026-12-23 that showed eight opens, all from the three tests above.

## Rule

A unit test that constructs production objects inherits every ambient input
those objects read. Before blaming load, timing, or the last commit, check
whether the assertion depends on machine state — then reproduce on a clean
checkout, which separates "my change broke it" from "this machine changed"
in one step. Production code that a unit test can reach should be handed its
config, not fetch it: a new per-session setting belongs on `SessionDefaults`,
and a test that cares about it passes the value in.
